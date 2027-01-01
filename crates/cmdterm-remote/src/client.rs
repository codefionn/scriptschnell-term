//! The client side: direct connections, the per-server master, `exec`, and
//! `trust`.
//!
//! `exec` is what `Environment::Remote` runs for every command and shell. It
//! connects to a master over a Unix socket in [`crate::runtime_dir`], and
//! starts one if none is listening. The master holds the one authenticated
//! TCP connection to the server and maps each `exec` client to a channel on
//! it, like OpenSSH's `ControlMaster`. It exits after `PERSIST` without
//! clients, or when the server connection ends.
//!
//! An `exec` with a session ([`crate::session`]) does not end with the
//! connection. It reconnects, attaches to the session again and asks for
//! the output it has not shown yet, and sends what was typed meanwhile.
//! `SIGUSR1` tells it that its terminal is hidden and `SIGUSR2` that it
//! shows again; it passes that on as [`Msg::Batch`], so the server sends a
//! hidden terminal's output in fewer, larger messages.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cmdterm_env::Environment;
use sha3::{Digest, Sha3_256};

use crate::Paths;
use crate::handshake::{self, Session};
use crate::keys::{self, HostTrust, Identity, PublicKey};
use crate::mux::spawn_writer_closing;
use crate::output::Decoder;
use crate::proto::{Msg, OpenSpec};
use crate::session::GONE_EXIT;
use crate::sys::UnixStream;
use crate::transport::{FrameRead, FrameWrite, Plain, Wakes};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the first address of a machine has for itself before the next
/// one is tried beside it.
const ADDRESS_STAGGER: Duration = Duration::from_millis(400);
/// How long a master waits without clients before it exits.
const PERSIST: Duration = Duration::from_secs(600);
/// How long `exec` waits for a new master to log in.
const MASTER_START_TIMEOUT: Duration = Duration::from_secs(40);
/// Output a master keeps for one `exec` that reads it slowly.
const ROUTE_LIMIT: usize = 16 << 20;

/// One `exec` client of a master: where the server's messages for its
/// channel go.
struct Route {
    queue: crate::queue::Sender<Msg>,
    /// The client's socket, shut down when the client is cut off.
    local: UnixStream,
    /// A terminal in a session, whose `exec` reconnects and resumes.
    session: bool,
}

type Routes = Mutex<HashMap<u32, Arc<Route>>>;

impl Route {
    /// Starts the thread that writes the server's messages to `local`.
    fn start(local: &UnixStream, session: bool) -> io::Result<Arc<Self>> {
        let (queue, rx) = crate::queue::bounded::<Msg>(ROUTE_LIMIT);
        let mut writer = Plain(local.try_clone()?);
        thread::spawn(move || {
            let mut buf = Vec::new();
            while let Some(msg) = rx.recv() {
                msg.encode(&mut buf);
                if writer.write_frame(&buf).is_err() {
                    break;
                }
            }
        });
        Ok(Arc::new(Self {
            queue,
            local: local.try_clone()?,
            session,
        }))
    }

    /// Queues `msg` for the client. When more than [`ROUTE_LIMIT`] waits,
    /// the master's reader waits for a command's client, which holds up
    /// the connection's other channels like a slow network would. A
    /// terminal's client is cut off instead: it reconnects and gets the
    /// output it missed from the session.
    fn deliver(&self, msg: Msg) {
        let cost = match &msg {
            Msg::Data(_, data) | Msg::Stderr(_, data) => data.len(),
            Msg::Compressed(_, header, _) | Msg::CompressedStderr(_, header, _) => header.size(),
            _ => 16,
        };
        let wait = self.session.then_some(Duration::ZERO);
        if self.queue.send(msg, cost, wait).is_err() {
            let _ = self.local.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// A lost connection's problem without what the line around it says
/// already: "could not connect to host:port: Connection refused (os error
/// 111)" is "Connection refused" after the target's name.
fn short_problem(problem: &str) -> &str {
    let problem = problem
        .split_once("could not connect to ")
        .map_or(problem, |(_, rest)| {
            rest.split_once(": ").map_or(rest, |(_, why)| why)
        });
    match problem.rfind(" (os error ") {
        Some(at) if problem.ends_with(')') => &problem[..at],
        _ => problem,
    }
}

/// How a session waits before it connects again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// Longer after every failure, up to [`MAX_RETRY`].
    Backoff,
    /// Until `known_hosts` changes: the server's key is not trusted, and
    /// asking again would only find that again.
    Trust,
    /// Every [`REFUSED_RETRY`]: the server refused the key, until someone
    /// allows it there.
    Refused,
}

/// How long a session the server refused waits between tries, so it does
/// not use up the attempts the server allows its address.
const REFUSED_RETRY: Duration = Duration::from_secs(60);

/// The line a session shows for a lost connection, in the app's language
/// when the app runs it, and how it waits.
fn describe_problem(problem: &str) -> (String, Wait) {
    let language = std::env::var(cmdterm_env_language_var()).ok();
    let de = language.as_deref() == Some("de");
    let in_app = language.is_some();
    let pick = |en: &str, de_text: &str| if de { de_text } else { en }.to_owned();
    if problem.contains(" CHANGED to ") {
        let text = if in_app {
            pick(
                "its key changed. If that was on purpose, forget it in Remote machines, then compare and trust the new key; this terminal connects then",
                "sein Schlüssel hat sich geändert. War das gewollt, vergiss ihn unter Entfernte Rechner, vergleiche dann den neuen Schlüssel und vertraue ihm; dieses Terminal verbindet sich dann",
            )
        } else {
            short_problem(problem).to_owned()
        };
        return (text, Wait::Trust);
    }
    if problem.contains("is not trusted yet") {
        let text = if in_app {
            pick(
                "its key is not trusted yet. Trust it in Remote machines; this terminal connects then",
                "sein Schlüssel ist noch nicht vertraut. Vertraue ihm unter Entfernte Rechner; dieses Terminal verbindet sich dann",
            )
        } else {
            short_problem(problem).to_owned()
        };
        return (text, Wait::Trust);
    }
    if problem.contains("too many attempts") {
        return (
            pick(
                "it is busy after too many tries from here; trying again in a minute",
                "er ist nach zu vielen Versuchen von hier ausgelastet; neuer Versuch in einer Minute",
            ),
            Wait::Refused,
        );
    }
    if problem.contains("server refused login") {
        return (
            pick(
                "it does not allow your key yet; trying again every minute",
                "es lässt deinen Schlüssel noch nicht zu; neuer Versuch jede Minute",
            ),
            Wait::Refused,
        );
    }
    let short = short_problem(problem);
    let words = match short.to_lowercase().as_str() {
        "connection refused" => pick("nothing answers on its port", "Port antwortet nicht"),
        "connection lost" => pick("connection lost", "Verbindung verloren"),
        text if text.contains("timed out") => {
            pick("no answer in time", "keine Antwort rechtzeitig")
        }
        text if text.contains("did not resolve") => pick("unknown host", "unbekannter Host"),
        text if text.contains("unreachable") => {
            pick("network unreachable", "Netz nicht erreichbar")
        }
        _ if de => format!("Verbindung unterbrochen ({short})"),
        _ => short.to_owned(),
    };
    (words, Wait::Backoff)
}

/// The variable through which the app names its language
/// (`cmdterm_env::CLIENT_LANGUAGE_VAR`; this crate does not depend on it).
fn cmdterm_env_language_var() -> &'static str {
    "CMDTERM_REMOTE_UI_LANGUAGE"
}

/// Waits until `known_hosts` changes, as trusting or forgetting a machine
/// does, and at most [`MAX_TRUST_WAIT`]. Reads only the local file.
fn wait_for_trust(paths: &Paths) {
    let path = paths.known_hosts();
    let before = std::fs::read(&path).ok();
    let start = std::time::Instant::now();
    while start.elapsed() < MAX_TRUST_WAIT {
        thread::sleep(Duration::from_secs(1));
        if std::fs::read(&path).ok() != before {
            return;
        }
    }
}

/// The longest a session waits for `known_hosts` before it asks the
/// server again anyway.
const MAX_TRUST_WAIT: Duration = Duration::from_secs(600);

/// Connects and logs in to `address`, trusting only keys in `known_hosts`.
/// `a,b` logs in to `b` through `a` ([`crate::jump`]), and `known_hosts`
/// must trust `b`'s key under `b`.
pub fn connect(paths: &Paths, address: &str) -> io::Result<Session<TcpStream>> {
    let known_hosts = paths.known_hosts();
    let (via, host) = crate::jump::split(address);
    // A machine in the book is reached on any of its addresses, and only
    // its own key counts there.
    if via.is_none() {
        let book = crate::book::Book::load(&paths.book());
        if let Some(machine) = book.resolve(host)
            && let Some(key) = machine.public_key()
            // A machine names itself, so its name never takes over a host
            // that `known_hosts` knows with another key.
            && (machine.has_address(host)
                || keys::host_trust(&known_hosts, &crate::book::with_port(host), &key)?
                    != HostTrust::Changed)
        {
            let mut last = io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} has no address", machine.name),
            );
            let mut stranger = None;
            let identity = paths.load_identity()?;
            for (candidate, stream) in Dial::new(book.candidates(host)) {
                let name = &machine.name;
                let mut known = false;
                let result = stream.and_then(|stream| {
                    log_in(stream, &identity, |seen| {
                        if *seen == key {
                            known = true;
                            return Ok(());
                        }
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!(
                                "the machine at {candidate} is not {name}: its key is {}. \
                                 Someone may be intercepting the connection",
                                seen.fingerprint()
                            ),
                        ))
                    })
                });
                match result {
                    Ok(session) => return Ok(session),
                    // The machine refused the login: another of its addresses
                    // would not change the answer.
                    Err(error) if known && error.kind() == io::ErrorKind::PermissionDenied => {
                        return Err(error);
                    }
                    // Another machine has the address, as after a laptop
                    // moved to a network with the same addresses. Ours may
                    // still answer on another one.
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        stranger.get_or_insert(error);
                    }
                    Err(error) => last = error,
                }
            }
            return Err(stranger.unwrap_or(last));
        }
    }
    connect_with(paths, address, |key| {
        match keys::host_trust(&known_hosts, host, key)? {
            HostTrust::Trusted => Ok(()),
            HostTrust::Unknown => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the key of {host} is not trusted yet ({}). \
                     Run `scriptschnell-term-remote trust {address}` and compare the fingerprint",
                    key.fingerprint()
                ),
            )),
            HostTrust::Changed => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the key of {host} CHANGED to {}. Someone may be intercepting the \
                     connection. If the server got a new key on purpose, remove its line \
                     from {} and trust it again",
                    key.fingerprint(),
                    known_hosts.display()
                ),
            )),
        }
    })
}

/// What a command run with [`call`] printed and its exit code.
pub struct CallOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs `program` with `args` on the server at `address` over a direct
/// connection with this machine's identity (see [`connect`]), gives it
/// `input` and waits up to `timeout` for it to end. Servers use it to
/// reach other servers, such as the one that keeps their vault.
pub fn call(
    paths: &Paths,
    address: &str,
    program: &str,
    args: &[&str],
    input: &[u8],
    timeout: Duration,
) -> io::Result<CallOutput> {
    let session = connect(paths, address)?;
    let (mut reader, mut writer) = (session.reader, session.writer);
    let spec = OpenSpec {
        program: program.to_owned(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        ..OpenSpec::default()
    };
    let mut buf = Vec::new();
    for msg in [
        Msg::Open(1, spec),
        Msg::Data(1, input.to_vec()),
        Msg::Eof(1),
    ] {
        if matches!(&msg, Msg::Data(_, data) if data.is_empty()) {
            continue;
        }
        msg.encode(&mut buf);
        writer.write_frame(&buf)?;
    }
    buf.fill(0);
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut out = CallOutput {
            code: -1,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        let mut frame = Vec::new();
        let result = loop {
            match reader.read_frame(&mut frame) {
                Ok(true) => {}
                Ok(false) => break Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Err(error) => break Err(error),
            }
            match Msg::decode(&frame) {
                Ok(Msg::Data(1, data)) => out.stdout.extend_from_slice(&data),
                Ok(Msg::Stderr(1, data)) => out.stderr.extend_from_slice(&data),
                Ok(Msg::Exit(1, code)) => {
                    out.code = code;
                    break Ok(out);
                }
                Ok(Msg::OpenFailed(1, why)) => break Err(io::Error::other(why)),
                Ok(_) => {}
                Err(error) => break Err(error),
            }
        };
        let _ = tx.send(result);
    });
    let result = rx.recv_timeout(timeout).map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{address} did not answer within {}s", timeout.as_secs()),
        )
    })?;
    let mut close = Vec::new();
    Msg::Close(1).encode(&mut close);
    let _ = writer.write_frame(&close);
    result
}

/// Connects to `address` without trusting any key yet, for pairing: the
/// pairing itself proves the key. Returns the session and the key.
pub fn connect_untrusted(
    paths: &Paths,
    address: &str,
) -> io::Result<(Session<TcpStream>, PublicKey)> {
    let seen: Arc<Mutex<Option<PublicKey>>> = Arc::default();
    let stash = seen.clone();
    let session = connect_with(paths, address, move |key| {
        *stash.lock().unwrap() = Some(key.clone());
        Ok(())
    })?;
    let key = seen
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| io::Error::other("no key received"))?;
    Ok((session, key))
}

/// Runs `program` with `args` as channel `id` of `session`, gives it
/// `input` and reads until it exits. `on_line` sees each line of output as
/// it arrives. Returns the exit code, the output and the error output.
pub fn exchange(
    session: &mut Session<TcpStream>,
    id: u32,
    program: &str,
    args: &[&str],
    input: &[u8],
    mut on_line: impl FnMut(&[u8]),
) -> io::Result<CallOutput> {
    let spec = OpenSpec {
        program: program.to_owned(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        ..OpenSpec::default()
    };
    let mut buf = Vec::new();
    let mut msgs = vec![Msg::Open(id, spec)];
    if !input.is_empty() {
        msgs.push(Msg::Data(id, input.to_vec()));
    }
    msgs.push(Msg::Eof(id));
    for msg in msgs {
        buf.clear();
        msg.encode(&mut buf);
        session.writer.write_frame(&buf)?;
    }
    let mut out = CallOutput {
        code: -1,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let mut seen = 0;
    let mut frame = Vec::new();
    loop {
        if !session.reader.read_frame(&mut frame)? {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        match Msg::decode(&frame)? {
            Msg::Data(got, data) if got == id => {
                out.stdout.extend_from_slice(&data);
                while let Some(end) = out.stdout[seen..].iter().position(|b| *b == b'\n') {
                    on_line(&out.stdout[seen..seen + end]);
                    seen += end + 1;
                }
            }
            Msg::Stderr(got, data) if got == id => out.stderr.extend_from_slice(&data),
            Msg::Exit(got, code) if got == id => {
                out.code = code;
                buf.clear();
                Msg::Close(id).encode(&mut buf);
                let _ = session.writer.write_frame(&buf);
                return Ok(out);
            }
            Msg::OpenFailed(got, why) if got == id => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    crate::sanitize_terminal_text(&why),
                ));
            }
            _ => {}
        }
    }
}

fn connect_with(
    paths: &Paths,
    address: &str,
    check_host: impl FnOnce(&PublicKey) -> io::Result<()>,
) -> io::Result<Session<TcpStream>> {
    let identity = paths.load_identity()?;
    let stream = match crate::jump::split(address) {
        (Some(via), last) => crate::jump::connect(paths, via, last)?,
        (None, _) => tcp_connect(address)?,
    };
    log_in(stream, &identity, check_host)
}

/// Runs the handshake on `stream`.
fn log_in(
    stream: TcpStream,
    identity: &Identity,
    check_host: impl FnOnce(&PublicKey) -> io::Result<()>,
) -> io::Result<Session<TcpStream>> {
    stream.set_nodelay(true)?;
    crate::transport::keep_alive(&stream);
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    let control = stream.try_clone()?;
    let session = handshake::client(stream, identity, check_host)?;
    control.set_read_timeout(None)?;
    Ok(session)
}

/// Connects to the addresses of one machine and yields them as they answer
/// or fail. The next address starts when one failed or the last had
/// [`ADDRESS_STAGGER`] for itself, so an address of a network this machine
/// left does not hold up the others until it times out.
struct Dial {
    addresses: std::vec::IntoIter<String>,
    /// Addresses tried that did not answer yet.
    open: usize,
    answered: mpsc::Sender<(String, io::Result<TcpStream>)>,
    answers: mpsc::Receiver<(String, io::Result<TcpStream>)>,
}

impl Dial {
    fn new(addresses: Vec<String>) -> Self {
        let (answered, answers) = mpsc::channel();
        Self {
            addresses: addresses.into_iter(),
            open: 0,
            answered,
            answers,
        }
    }
}

impl Iterator for Dial {
    type Item = (String, io::Result<TcpStream>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // One that answered during the last handshake goes first.
            let answer = match self.answers.try_recv() {
                Ok(answer) => Some(answer),
                Err(_) => match self.addresses.next() {
                    Some(address) => {
                        self.open += 1;
                        let answered = self.answered.clone();
                        thread::spawn(move || {
                            let stream = tcp_connect(&address);
                            let _ = answered.send((address, stream));
                        });
                        self.answers.recv_timeout(ADDRESS_STAGGER).ok()
                    }
                    None if self.open == 0 => return None,
                    None => self.answers.recv().ok(),
                },
            };
            if answer.is_some() {
                self.open -= 1;
                return answer;
            }
        }
    }
}

pub(crate) fn tcp_connect(address: &str) -> io::Result<TcpStream> {
    let mut last = io::Error::new(
        io::ErrorKind::NotFound,
        format!("{address} did not resolve"),
    );
    for addr in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(io::Error::new(
        last.kind(),
        format!("could not connect to {address}: {last}"),
    ))
}

/// What `trust` saw.
pub enum TrustOutcome {
    AlreadyTrusted,
    Added,
    Declined,
}

/// Fetches the server key of `address` and records it in `known_hosts` once
/// `confirm` accepts its fingerprint. The client key is never sent.
pub fn trust(
    paths: &Paths,
    address: &str,
    confirm: impl FnOnce(&PublicKey, HostTrust) -> bool,
) -> io::Result<TrustOutcome> {
    let (key, state) = fetch_host_key(paths, address)?;
    let known_hosts = paths.known_hosts();
    if state == HostTrust::Trusted {
        return Ok(TrustOutcome::AlreadyTrusted);
    }
    if state == HostTrust::Changed || !confirm(&key, state) {
        return Ok(TrustOutcome::Declined);
    }
    keys::trust_host(&known_hosts, crate::jump::split(address).1, &key)?;
    Ok(TrustOutcome::Added)
}

/// Fetches the server key of `address` and what `known_hosts` says about
/// it, without logging in. The client key is never sent.
pub fn fetch_host_key(paths: &Paths, address: &str) -> io::Result<(PublicKey, HostTrust)> {
    let seen: Arc<Mutex<Option<PublicKey>>> = Arc::default();
    let stash = seen.clone();
    let result = connect_with(paths, address, move |key| {
        *stash.lock().unwrap() = Some(key.clone());
        Err(io::Error::other("scriptschnell-term-remote: key fetched"))
    });
    let Some(key) = seen.lock().unwrap().take() else {
        return Err(result
            .err()
            .unwrap_or_else(|| io::Error::other("no key received")));
    };
    let state = keys::host_trust(&paths.known_hosts(), crate::jump::split(address).1, &key)?;
    Ok((key, state))
}

/// The control socket of the master for `address` under these paths.
pub fn master_socket(paths: &Paths, address: &str) -> PathBuf {
    let mut hasher = Sha3_256::new();
    hasher.update(paths.dir.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    hasher.update(address.as_bytes());
    let digest = hasher.finalize();
    let name: String = digest[..10].iter().map(|b| format!("{b:02x}")).collect();
    crate::runtime_dir().join(format!("{name}.sock"))
}

/// What [`lock_or_find`] found.
pub(crate) enum Helper {
    /// Another one listens already.
    Listens,
    /// The lock is ours. `waited` when another helper held it before.
    Ours { waited: bool },
}

/// Takes `lock` for the helper that will listen on `socket`, unless
/// another one listens there already. A helper holds its lock while it
/// runs, so one started at the same time waits for the first to listen, not
/// for it to exit.
pub(crate) fn lock_or_find(lock: &std::fs::File, socket: &std::path::Path) -> io::Result<Helper> {
    let mut waited = false;
    loop {
        let locked = match lock.try_lock() {
            Ok(()) => true,
            Err(std::fs::TryLockError::WouldBlock) => false,
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        };
        if UnixStream::connect(socket).is_ok() {
            return Ok(Helper::Listens);
        }
        if locked {
            return Ok(Helper::Ours { waited });
        }
        waited = true;
        thread::sleep(Duration::from_millis(20));
    }
}

/// Runs the master for `address`. Prints `ready` or `error: ...` on stdout
/// once, then serves until idle. Never writes to stdout or stderr afterwards,
/// because nobody reads them by then.
pub fn run_master(paths: &Paths, address: &str) -> io::Result<()> {
    // Ignore hangups from the terminal of the exec that started us.
    crate::sys::ignore_hangup();
    let socket = master_socket(paths, address);
    crate::create_runtime_dir()?;
    let mut lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(socket.with_extension("lock"))?;
    let Helper::Ours { waited } = lock_or_find(&lock, &socket)? else {
        println!("ready");
        return Ok(());
    };
    // While the server is out of reach every terminal starts a master, and
    // only one tries at a time. The ones that waited for it take its answer,
    // which it left in the lock file: were each to try in turn, the last
    // would wait for all their timeouts.
    if waited {
        let mut failed = String::new();
        let _ = lock.read_to_string(&mut failed);
        if !failed.is_empty() {
            println!("error: {failed}");
            return Err(io::Error::other(failed));
        }
    }
    lock.set_len(0)?;
    let session = match connect(paths, address) {
        Ok(session) => session,
        Err(error) => {
            let line = error.to_string().replace(['\r', '\n'], " ");
            let _ = lock.write_all(line.as_bytes());
            println!("error: {line}");
            return Err(error);
        }
    };
    let _ = std::fs::remove_file(&socket);
    // Mode 0600 from creation, so no local user can drive this connection
    // even if the runtime directory is ever reachable.
    let listener = crate::sys::bind_private_socket(&socket)?;
    println!("ready");
    let _ = io::stdout().flush();

    let routes: Arc<Routes> = Arc::default();
    let (remote_tx, remote_rx) = mpsc::sync_channel::<Msg>(crate::exec::OUTBOX_DEPTH);
    if let Ok(stream) = session.reader.stream().try_clone() {
        thread::spawn(move || probe_after_sleep(&stream));
    }
    // The server is gone. Clients see their sockets close.
    let server_gone = {
        let (socket, routes) = (socket.clone(), routes.clone());
        move || {
            let _ = std::fs::remove_file(&socket);
            routes.lock().unwrap().clear();
            thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        }
    };
    // The reader may wait for a client that does not read, so it alone would
    // not always notice.
    spawn_writer_closing(session.writer, remote_rx, server_gone.clone());

    let reader_routes = routes.clone();
    let mut remote_reader = session.reader;
    thread::spawn(move || {
        let mut buf = Vec::new();
        while let Ok(true) = remote_reader.read_frame(&mut buf) {
            let Ok(msg) = Msg::decode(&buf) else { break };
            // Delivered without the lock, which a waiting route would hold.
            let route = reader_routes.lock().unwrap().get(&msg.channel()).cloned();
            if let Some(route) = route {
                route.deliver(msg);
            }
        }
        server_gone();
    });

    let idle_routes = routes.clone();
    let idle_socket = socket.clone();
    let persist = std::env::var("CMDTERM_REMOTE_PERSIST_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(PERSIST, Duration::from_secs);
    thread::spawn(move || {
        let mut idle_since = Instant::now();
        loop {
            thread::sleep(Duration::from_secs(1).min(persist));
            if !idle_routes.lock().unwrap().is_empty() {
                idle_since = Instant::now();
            } else if idle_since.elapsed() >= persist {
                let _ = std::fs::remove_file(&idle_socket);
                std::process::exit(0);
            }
        }
    });

    let next_id = Arc::new(AtomicU32::new(1));
    for local in listener.incoming() {
        let Ok(local) = local else { continue };
        let routes = routes.clone();
        let remote_tx = remote_tx.clone();
        let next_id = next_id.clone();
        thread::spawn(move || {
            let _ = forward_client(local, &routes, &remote_tx, &next_id);
        });
    }
    Ok(())
}

/// Asks the server for a sign of life whenever this machine woke up: it, or
/// a router on the way, may have dropped the connection meanwhile.
fn probe_after_sleep(stream: &TcpStream) {
    let mut wakes = Wakes::default();
    let mut probing: Option<Instant> = None;
    loop {
        thread::sleep(Duration::from_secs(1));
        if wakes.woke() {
            crate::transport::probe(stream);
            probing = Some(Instant::now());
        } else if probing.is_some_and(|since| since.elapsed() >= crate::transport::PROBE) {
            crate::transport::keep_alive(stream);
            probing = None;
        }
    }
}

/// Carries one exec client's channel between its Unix socket and the server.
fn forward_client(
    local: UnixStream,
    routes: &Routes,
    remote: &mpsc::SyncSender<Msg>,
    next_id: &AtomicU32,
) -> io::Result<()> {
    let mut reader = Plain(local.try_clone()?);
    let mut buf = Vec::new();
    if !reader.read_frame(&mut buf)? {
        return Ok(());
    }
    let Msg::Open(_, spec) = Msg::decode(&buf)? else {
        return Ok(());
    };
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let session = !spec.session.is_empty() && spec.pty.is_some();
    routes
        .lock()
        .unwrap()
        .insert(id, Route::start(&local, session)?);
    // Closes the socket; Windows' stand-in for it has nothing to close.
    #[cfg_attr(not(unix), allow(clippy::drop_non_drop))]
    drop(local);
    let result = (|| {
        remote
            .send(Msg::Open(id, spec))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        while reader.read_frame(&mut buf)? {
            let msg = Msg::decode(&buf)?;
            if matches!(msg, Msg::Close(_)) {
                break;
            }
            remote
                .send(msg.with_channel(id))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(())
    })();
    let _ = remote.send(Msg::Close(id));
    routes.lock().unwrap().remove(&id);
    result
}

/// Connects to the master for `address`, starting one if needed.
pub fn master_connection(paths: &Paths, address: &str) -> io::Result<UnixStream> {
    helper_connection(
        paths,
        &master_socket(paths, address),
        &["master", "--target", address],
        &format!("{address}: login"),
    )
}

/// Connects to the background helper listening on `socket`. If none
/// listens, starts `scriptschnell-term-remote <args>`, which prints `ready` or
/// `error: ...` once it listens or gives up.
pub(crate) fn helper_connection(
    paths: &Paths,
    socket: &std::path::Path,
    args: &[&str],
    what: &str,
) -> io::Result<UnixStream> {
    if let Ok(stream) = UnixStream::connect(socket) {
        return Ok(stream);
    }
    let exe = std::env::current_exe()?;
    let mut command = Environment::Local.command(exe);
    if paths.single {
        command = command.arg("--config-dir").arg(&paths.config_dir);
    }
    let mut command = command.args(args).to_std();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Out of the terminal's process group, so closing the panel that
    // started it does not end the connection other panels share.
    crate::sys::own_process_group(&mut command);
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    // Reap the master when it exits so it does not linger as a zombie.
    thread::spawn(move || {
        let _ = child.wait();
    });
    let line = rx
        .recv_timeout(MASTER_START_TIMEOUT)
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("{what} timed out")))?;
    let line = line.trim();
    if line != "ready" {
        let message = line.strip_prefix("error: ").unwrap_or(line);
        let message = if message.is_empty() {
            "could not start the background helper"
        } else {
            message
        };
        return Err(io::Error::other(message.to_owned()));
    }
    UnixStream::connect(socket)
}

/// Where an `exec` runs.
pub enum ExecTarget {
    /// A server, `host:port`.
    Remote(String),
    /// The local VM daemon. The VM name is in the spec.
    LocalVm,
}

impl std::fmt::Display for ExecTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Remote(address) => f.write_str(address),
            Self::LocalVm => f.write_str("local VMs"),
        }
    }
}

/// Options of one `exec`.
pub struct ExecOptions {
    pub target: ExecTarget,
    pub spec: OpenSpec,
    /// Unix sockets to forward while the command runs, as (path on the
    /// remote machine, path here). See [`crate::relay`].
    pub forwards: Vec<(String, PathBuf)>,
    /// Connect straight to the server instead of through a master.
    pub direct: bool,
    /// Only attach to `spec.session`: exit with [`GONE_EXIT`] instead of
    /// starting the program when no such session runs.
    pub attach: bool,
}

/// Runs one command remotely, wired to this process's stdio. Returns the
/// exit code to exit with.
pub fn exec(paths: &Paths, mut options: ExecOptions) -> i32 {
    let result = if options.spec.session.is_empty() || options.spec.pty.is_none() {
        exec_inner(paths, &mut options)
    } else {
        exec_session(paths, &options)
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("scriptschnell-term-remote: {}: {error}", options.target);
            255
        }
    }
}

/// A connection to `target` that carries one channel.
fn channel_connection(
    paths: &Paths,
    target: &ExecTarget,
    direct: bool,
) -> io::Result<(Box<dyn FrameRead>, Box<dyn FrameWrite>)> {
    Ok(match target {
        ExecTarget::Remote(address) if direct => {
            let session = connect(paths, address)?;
            (Box::new(session.reader), Box::new(session.writer))
        }
        ExecTarget::Remote(address) => {
            let stream = master_connection(paths, address)?;
            (
                Box::new(Plain(stream.try_clone()?)),
                Box::new(Plain(stream)),
            )
        }
        ExecTarget::LocalVm => {
            let stream = crate::local::vmd_connection(paths)?;
            (
                Box::new(Plain(stream.try_clone()?)),
                Box::new(Plain(stream)),
            )
        }
    })
}

/// Starts the relays of `options.forwards`, each on a connection of its
/// own, and waits until each listens or gave up. A forward that fails
/// leaves the command without it.
fn start_forwards(paths: &Paths, options: &ExecOptions) {
    let mut waiting = Vec::new();
    for (inside, local) in &options.forwards {
        let Ok((reader, writer)) = channel_connection(paths, &options.target, options.direct)
        else {
            continue;
        };
        let (ready, listening) = mpsc::sync_channel(1);
        let (vm, session) = (options.spec.vm.clone(), options.spec.session.clone());
        let (inside, local) = (inside.clone(), local.clone());
        thread::spawn(move || {
            crate::relay::forward(reader, writer, vm, session, inside, local, ready);
        });
        waiting.push(listening);
    }
    let deadline = Instant::now() + crate::relay::READY_TIMEOUT;
    for listening in waiting {
        let _ = listening.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

fn exec_inner(paths: &Paths, options: &mut ExecOptions) -> io::Result<i32> {
    let (mut reader, writer) = channel_connection(paths, &options.target, options.direct)?;
    start_forwards(paths, options);
    let writer = Arc::new(Mutex::new(writer));
    let send = {
        let writer = writer.clone();
        move |msg: Msg| {
            let mut buf = Vec::new();
            msg.encode(&mut buf);
            writer.lock().unwrap().write_frame(&buf)
        }
    };

    let pty = options.spec.pty.is_some();
    let _raw = if pty {
        options.spec.pty = Some(terminal_size().unwrap_or((80, 24)));
        RawMode::enter()
    } else {
        None
    };
    send(Msg::Open(0, options.spec.clone()))?;

    let stdin_send = send.clone();
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if stdin_send(Msg::Data(0, buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = stdin_send(Msg::Eof(0));
    });
    #[cfg(unix)]
    if pty
        && let Ok(mut signals) =
            signal_hook::iterator::Signals::new([signal_hook::consts::SIGWINCH])
    {
        let resize_send = send.clone();
        thread::spawn(move || {
            for _ in signals.forever() {
                if let Some((cols, rows)) = terminal_size()
                    && resize_send(Msg::Resize(0, cols, rows)).is_err()
                {
                    break;
                }
            }
        });
    }

    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let mut buf = Vec::new();
    let mut decoder = Decoder::default();
    let mut error_decoder = Decoder::default();
    while reader.read_frame(&mut buf)? {
        match Msg::decode(&buf)? {
            msg @ (Msg::Data(..) | Msg::Compressed(..)) => {
                stdout.write_all(decoder.output(&msg)?)?;
                stdout.flush()?;
            }
            msg @ (Msg::Stderr(..) | Msg::CompressedStderr(..)) => {
                stderr.write_all(error_decoder.output(&msg)?)?;
                stderr.flush()?;
            }
            Msg::Exit(_, code) => {
                let _ = send(Msg::Close(0));
                return Ok(code);
            }
            Msg::OpenFailed(_, message) => {
                let _ = send(Msg::Close(0));
                return Err(io::Error::other(message));
            }
            _ => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "connection lost",
    ))
}

/// Input typed while the connection is down, sent once it is back.
const MAX_PENDING: usize = 64 * 1024;
/// Shortest wait between reconnect attempts.
const MIN_RETRY: Duration = Duration::from_secs(1);
/// Longest wait between reconnect attempts.
const MAX_RETRY: Duration = Duration::from_secs(15);

/// The connection of a session's `exec`, while there is one.
#[derive(Default)]
struct Link {
    writer: Option<Box<dyn FrameWrite>>,
    /// Input that waits for the next connection.
    pending: Vec<u8>,
    buf: Vec<u8>,
    /// The server of this connection takes [`Msg::Batch`].
    batches: bool,
    /// The terminal is hidden: `SIGUSR1` set it, `SIGUSR2` cleared it.
    hidden: bool,
}

impl Link {
    /// False when there is no connection or the write failed.
    fn send(&mut self, msg: &Msg) -> bool {
        let Some(writer) = &mut self.writer else {
            return false;
        };
        msg.encode(&mut self.buf);
        if writer.write_frame(&self.buf).is_err() {
            self.writer = None;
            return false;
        }
        true
    }

    /// Tells the server whether the terminal is hidden, where it takes
    /// that.
    #[cfg(unix)]
    fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
        if self.batches {
            self.send(&Msg::Batch(0, hidden));
        }
    }

    fn input(&mut self, data: &[u8]) {
        if !self.send(&Msg::Data(0, data.to_vec())) {
            let room = MAX_PENDING.saturating_sub(self.pending.len());
            self.pending
                .extend_from_slice(&data[..data.len().min(room)]);
        }
    }
}

/// How one connection of a session's `exec` ended.
enum Step {
    Exit(i32),
    Fatal(io::Error),
    /// Retry this attachment from the last complete block without compression.
    InvalidOutput(io::Error),
    /// The connection failed or dropped; try again. `attached` when it
    /// showed the session before.
    Lost {
        problem: String,
        attached: bool,
    },
    /// The server does not have the session.
    Gone,
}

/// [`exec_inner`] for a session: survives lost connections.
fn exec_session(paths: &Paths, options: &ExecOptions) -> io::Result<i32> {
    let link = Arc::new(Mutex::new(Link::default()));
    // First, so the app's signals never meet their default action, which
    // ends the process.
    #[cfg(unix)]
    if let Ok(mut signals) = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGUSR1,
        signal_hook::consts::SIGUSR2,
    ]) {
        let batch_link = link.clone();
        thread::spawn(move || {
            for signal in signals.forever() {
                let hidden = signal == signal_hook::consts::SIGUSR1;
                batch_link.lock().unwrap().set_hidden(hidden);
            }
        });
    }
    let _raw = RawMode::enter();
    let stdin_link = link.clone();
    // Read apart from sending: a connection that died unnoticed, as while the
    // machine slept, takes nothing for a while, and the app's window would
    // wait for room in the PTY with it.
    let (typed, input) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for data in input {
            stdin_link.lock().unwrap().input(&data);
        }
    });
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = vec![0u8; 16 * 1024];
        // A PTY has no end of input to pass on.
        while let Ok(n @ 1..) = stdin.read(&mut buf) {
            if typed.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    #[cfg(unix)]
    if let Ok(mut signals) = signal_hook::iterator::Signals::new([signal_hook::consts::SIGWINCH]) {
        let resize_link = link.clone();
        thread::spawn(move || {
            for _ in signals.forever() {
                if let Some((cols, rows)) = terminal_size() {
                    resize_link
                        .lock()
                        .unwrap()
                        .send(&Msg::Resize(0, cols, rows));
                }
            }
        });
    }

    // Bytes of the session's output shown so far, once attached.
    let mut received: Option<u64> = None;
    // An open went out before. Until `Attached` arrived, it may have
    // started the program, which may have exited since.
    let mut opened = false;
    // Sent with every open of this run, so the server tells its exit from
    // that of an earlier program under the same name.
    let mut run = [0u8; 8];
    getrandom::fill(&mut run).map_err(io::Error::other)?;
    let run = Some(u64::from_be_bytes(run));
    let mut retry = MIN_RETRY;
    let mut shown_problem = String::new();
    let mut deflate = options.spec.deflate;
    loop {
        let step = match channel_connection(paths, &options.target, options.direct) {
            Err(error) => Step::Lost {
                problem: error.to_string(),
                attached: false,
            },
            Ok((reader, writer)) => {
                start_forwards(paths, options);
                let mut spec = options.spec.clone();
                spec.pty = Some(terminal_size().unwrap_or((80, 24)));
                spec.deflate = deflate;
                // Every server with sessions answers a resume of one it does
                // not have without starting anything, so `attach` asks for
                // the output from its start.
                spec.resume = received.or(options.attach.then_some(0));
                spec.exit_if_ended = opened && received.is_none();
                spec.run = run;
                // Even a failed write may have reached the server.
                opened = true;
                {
                    let mut link = link.lock().unwrap();
                    link.writer = Some(writer);
                    link.batches = false;
                    if link.send(&Msg::Open(0, spec)) {
                        let pending = std::mem::take(&mut link.pending);
                        if !pending.is_empty() {
                            link.input(&pending);
                        }
                    }
                }
                let step = session_connection(reader, &link, &mut received, &options.spec.session);
                link.lock().unwrap().writer = None;
                step
            }
        };
        match step {
            // Its program ended before this `exec` was there to show it.
            Step::Exit(_) if options.attach && received.is_none() => return Ok(GONE_EXIT),
            Step::Exit(code) => return Ok(code),
            Step::Gone => {
                eprintln!(
                    "scriptschnell-term-remote: {}: {}",
                    options.target,
                    crate::session::gone(&options.spec.session)
                );
                return Ok(GONE_EXIT);
            }
            Step::InvalidOutput(_) if deflate && received.is_some() => deflate = false,
            Step::InvalidOutput(error) | Step::Fatal(error) => return Err(error),
            Step::Lost { problem, attached } => {
                // It worked in between, so this is a new problem.
                if attached {
                    retry = MIN_RETRY;
                    shown_problem.clear();
                }
                let (words, wait) = describe_problem(&problem);
                if problem != shown_problem {
                    // Goes to the terminal, outside the session's output.
                    let mut stderr = io::stderr();
                    let safe_problem = crate::sanitize_terminal_text(&words);
                    let line = match wait {
                        Wait::Backoff
                            if std::env::var(cmdterm_env_language_var()).as_deref() == Ok("de") =>
                        {
                            format!("[{}: {safe_problem}; neuer Versuch…]", options.target)
                        }
                        Wait::Backoff => {
                            format!("[{}: {safe_problem}; reconnecting…]", options.target)
                        }
                        Wait::Trust | Wait::Refused => {
                            format!("[{}: {safe_problem}]", options.target)
                        }
                    };
                    let _ = write!(stderr, "\r\n\x1b[2m{line}\x1b[0m\r\n");
                    let _ = stderr.flush();
                    shown_problem = problem;
                }
                let socket = match &options.target {
                    ExecTarget::Remote(address) if !options.direct => {
                        Some(master_socket(paths, address))
                    }
                    _ => None,
                };
                match wait {
                    Wait::Backoff => {
                        retry = if wait_to_retry(retry, socket.as_deref()) {
                            MIN_RETRY
                        } else {
                            (retry * 2).min(MAX_RETRY)
                        };
                    }
                    Wait::Trust => wait_for_trust(paths),
                    Wait::Refused => {
                        wait_to_retry(REFUSED_RETRY, socket.as_deref());
                    }
                }
            }
        }
    }
}

/// Waits `pause` before the next try. True when it ended early, though not
/// before [`MIN_RETRY`]: the machine woke up, or a master listens on
/// `socket`, so another terminal reached the server already.
fn wait_to_retry(pause: Duration, socket: Option<&std::path::Path>) -> bool {
    let started = Instant::now();
    let mut wakes = Wakes::default();
    let mut early = false;
    loop {
        let left = pause.saturating_sub(started.elapsed());
        if left.is_zero() {
            return false;
        }
        if early && started.elapsed() >= MIN_RETRY {
            return true;
        }
        thread::sleep(left.min(Duration::from_millis(250)));
        early |= wakes.woke()
            || socket.is_some_and(|socket| socket.exists() && UnixStream::connect(socket).is_ok());
    }
}

/// Shows a session's output from one connection until it ends.
fn session_connection(
    mut reader: Box<dyn FrameRead>,
    link: &Mutex<Link>,
    received: &mut Option<u64>,
    name: &str,
) -> Step {
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let mut attached = false;
    let mut heard = false;
    let mut buf = Vec::new();
    let mut decoder = Decoder::default();
    let problem = loop {
        match reader.read_frame(&mut buf) {
            Ok(true) => {}
            Ok(false) => break "connection lost".to_owned(),
            Err(error) => break error.to_string(),
        }
        let msg = match Msg::decode(&buf) {
            Ok(msg) => msg,
            Err(error) if attached => return Step::InvalidOutput(error),
            Err(error) => break error.to_string(),
        };
        heard = true;
        let shown = match msg {
            Msg::Data(..) | Msg::Compressed(..) => {
                let data = match decoder.output(&msg) {
                    Ok(data) => data,
                    Err(error) => return Step::InvalidOutput(error),
                };
                if attached {
                    *received = Some(received.unwrap_or(0) + data.len() as u64);
                }
                stdout.write_all(data).and_then(|()| stdout.flush())
            }
            Msg::Stderr(_, data) => stderr.write_all(&data).and_then(|()| stderr.flush()),
            Msg::Attached(_, attachment) => {
                decoder.reset();
                attached = true;
                *received = Some(attachment.offset);
                let mut link = link.lock().unwrap();
                link.batches = attachment.batches;
                if link.batches && link.hidden {
                    link.send(&Msg::Batch(0, true));
                }
                Ok(())
            }
            Msg::Exit(_, code) => {
                link.lock().unwrap().send(&Msg::Close(0));
                return Step::Exit(code);
            }
            Msg::OpenFailed(_, message) => {
                link.lock().unwrap().send(&Msg::Close(0));
                if message == crate::session::gone(name) {
                    return Step::Gone;
                }
                return Step::Fatal(io::Error::other(crate::sanitize_terminal_text(&message)));
            }
            _ => Ok(()),
        };
        if let Err(error) = shown {
            return Step::Fatal(error);
        }
    };
    if heard && !attached && received.is_none() {
        // A server from before sessions ran a plain channel, which ended
        // with the connection. One that attached before has sessions.
        return Step::Fatal(io::Error::new(io::ErrorKind::ConnectionAborted, problem));
    }
    Step::Lost { problem, attached }
}

#[cfg(windows)]
fn terminal_size() -> Option<(u16, u16)> {
    None
}

#[cfg(unix)]
fn terminal_size() -> Option<(u16, u16)> {
    let size = rustix::termios::tcgetwinsize(rustix::stdio::stdin()).ok()?;
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

/// Puts stdin's terminal in raw mode until dropped, so keys reach the remote
/// PTY unchanged, like `ssh -t`. Unix only: on Windows the console keeps
/// its mode.
struct RawMode {
    #[cfg(unix)]
    saved: rustix::termios::Termios,
}

impl RawMode {
    #[cfg(windows)]
    fn enter() -> Option<Self> {
        None
    }

    #[cfg(unix)]
    fn enter() -> Option<Self> {
        let stdin = rustix::stdio::stdin();
        if !rustix::termios::isatty(stdin) {
            return None;
        }
        let saved = rustix::termios::tcgetattr(stdin).ok()?;
        let mut raw = saved.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(stdin, rustix::termios::OptionalActions::Now, &raw).ok()?;
        Some(Self { saved })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = rustix::termios::tcsetattr(
            rustix::stdio::stdin(),
            rustix::termios::OptionalActions::Now,
            &self.saved,
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_bad_block_does_not_advance_the_resume_offset() {
        let mut frames = Plain(Vec::new());
        let mut buf = Vec::new();
        let attached = crate::proto::Attachment {
            offset: 509,
            batches: true,
            deflate: true,
        };
        let mut msg = crate::output::Encoder::default().encode(0, vec![b'x'; 8000]);
        let Msg::Compressed(_, _, data) = &mut msg else {
            panic!("expected compression");
        };
        data.pop();
        for frame in [Msg::Attached(0, attached), msg] {
            frame.encode(&mut buf);
            frames.write_frame(&buf).unwrap();
        }
        let reader = Box::new(Plain(io::Cursor::new(frames.0)));
        let mut received = None;
        let step = session_connection(reader, &Mutex::new(Link::default()), &mut received, "s");
        assert!(matches!(step, Step::InvalidOutput(_)));
        assert_eq!(received, Some(509));
    }

    /// An address nobody answers on, as one of a network this machine left,
    /// does not hold up the one that works.
    #[test]
    fn a_dead_address_does_not_hold_up_the_next_one() {
        // Takes no connection: its backlog is full.
        let full = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        rustix::net::listen(&full, 0).unwrap();
        let full = full.local_addr().unwrap();
        let _held: Vec<_> = (0..4)
            .map(|_| TcpStream::connect_timeout(&full, Duration::from_millis(100)))
            .collect();
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().to_string()
        };
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = open.local_addr().unwrap().to_string();

        let started = Instant::now();
        let mut dial = Dial::new(vec![closed.clone(), full.to_string(), open.clone()]);
        let (address, stream) = dial.next().unwrap();
        assert_eq!(address, closed);
        assert!(stream.is_err());
        let (address, _) = dial.next().unwrap();
        assert_eq!(address, open);
        assert!(started.elapsed() < Duration::from_secs(5));

        let mut none = Dial::new(Vec::new());
        assert!(none.next().is_none());
    }

    /// A terminal that waits for its next try goes on as soon as another
    /// one reached the server.
    #[test]
    fn a_listening_master_ends_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("m.sock");
        assert!(!wait_to_retry(Duration::from_millis(300), Some(&socket)));
        let _listener = crate::sys::bind_private_socket(&socket).unwrap();
        let started = Instant::now();
        assert!(wait_to_retry(Duration::from_secs(60), Some(&socket)));
        assert!(started.elapsed() >= MIN_RETRY);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A terminal's `exec` that stops reading is cut off once too much
    /// waits for it, instead of holding up the master's reader.
    #[test]
    fn a_terminal_route_that_does_not_read_is_cut_off() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let route = Route::start(&ours, true).unwrap();
        drop(ours);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            for _ in 0..(ROUTE_LIMIT >> 20) + 8 {
                route.deliver(Msg::Data(1, vec![b'x'; 1 << 20]));
            }
            let _ = done.send(route);
        });
        let _route = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("the master waited for a terminal that does not read");
        theirs
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut got = Vec::new();
        let _ = theirs.read_to_end(&mut got);
        assert!(got.len() < ((ROUTE_LIMIT >> 20) + 8) << 20);
    }
}
