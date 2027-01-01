//! The remote machine server.
//!
//! `scriptschnell-term-remote serve` runs it as a dedicated server, and the desktop app
//! runs it in a thread with `scriptschnell-term --serve`. Each TCP connection gets a
//! thread: handshake, then [`mux::serve`] until the client leaves.
//! `authorized_keys` is read per connection, so `scriptschnell-term-remote authorize`
//! takes effect without a restart. A server also dials the web servers in
//! `links.json` ([`crate::link`]) and serves them over that connection.

use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cmdterm_env::{PROJECT_VARS_VAR, ProjectVars};
use serde::Deserialize;

use crate::exec::{self, Channel, Outbox};
use crate::keys::{self, Identity, KeyOptions, PublicKey};
use crate::link::{self, Link};
use crate::mux::{self, Backend};
use crate::projects;
use crate::proto::OpenSpec;
use crate::sandboxes::GUEST_FORWARD_VAR;
use crate::session::{END_PROGRAM, LIST_PROGRAM, Sessions};
use crate::vm::{FirecrackerConfig, VmChannel, VmManager};
use crate::{Paths, handshake};

/// Most connections served at once.
const MAX_CONNECTIONS: usize = 256;
/// How often `links.json` is read again for links added meanwhile.
const LINKS_RESCAN: Duration = Duration::from_secs(10);
/// How long a client may take to finish the whole handshake, however
/// slowly it sends.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a guest may stay to pair or log in ([`crate::enroll`]).
const GUEST_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// `server.json`. A missing file means the defaults: the host is offered,
/// VMs are not.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Run channels without a VM directly on this machine. Keys with their
    /// own `host` or `vm-only` option in `authorized_keys` ignore it.
    #[serde(default = "yes")]
    pub offer_host: bool,
    #[serde(default)]
    pub firecracker: Option<FirecrackerConfig>,
    /// Seconds a session runs without a client before it ends. 0 keeps it
    /// until its program exits. Default: seven days.
    #[serde(default)]
    pub detached_secs: Option<u64>,
    /// Tell clients which repositories this machine's own `state.json`
    /// lists, so their sidebars show them. Needs host access. Keys with
    /// their own `projects` or `no-projects` option ignore it.
    #[serde(default = "yes")]
    pub share_projects: bool,
    /// Serve the web servers in `links.json` only in VMs, never on this
    /// machine itself. Default false: a linked web server gets the same
    /// host access as any client key whose `offer_host` allows, and every
    /// browser session of its account can open a shell here.
    #[serde(default)]
    pub web_links_vm_only: bool,
    /// Connect clients onwards to other servers (`a,b` targets, see
    /// [`crate::jump`]). Only keys that may run commands on this machine
    /// can, as they could open the same connection themselves. Default true.
    #[serde(default = "yes")]
    pub allow_jump: bool,
    /// Where the vault of clients' project secrets and agents' logins is
    /// (see [`crate::vault`]).
    #[serde(default)]
    pub vault: VaultConfig,
    /// Seconds a commit or tag signature in a client's sandbox waits for
    /// the client to sign it (see [`crate::sandboxes`]). Default: ten
    /// minutes.
    #[serde(default)]
    pub sign_wait_secs: Option<u64>,
    /// How people log in to this server (see [`crate::enroll`]).
    #[serde(default)]
    pub login: crate::enroll::LoginConfig,
}

/// `vault` in `server.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultConfig {
    /// Another server (`host:port`) that keeps this server's vault, under
    /// this server's key. That server lists the key with the `storage`
    /// option and this one trusts its host key (`known_hosts`). Unset
    /// keeps the vault in this server's data directory.
    #[serde(default)]
    pub remote: Option<String>,
}

fn yes() -> bool {
    true
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            offer_host: true,
            firecracker: None,
            detached_secs: None,
            share_projects: true,
            web_links_vm_only: false,
            allow_jump: true,
            vault: VaultConfig::default(),
            sign_wait_secs: None,
            login: crate::enroll::LoginConfig::default(),
        }
    }
}

impl ServerConfig {
    /// Whether a key with `options` may run commands on the host itself.
    pub fn host_for(&self, options: &KeyOptions) -> bool {
        options.host.unwrap_or(self.offer_host)
    }

    /// Whether a key with `options` may ask for the shared projects.
    pub fn projects_for(&self, options: &KeyOptions) -> bool {
        self.host_for(options) && options.projects.unwrap_or(self.share_projects)
    }

    /// The options a web link in `links.json` serves with: VMs only when
    /// `web_links_vm_only` is set, else the same defaults as any client key.
    pub fn link_options(&self) -> KeyOptions {
        if self.web_links_vm_only {
            KeyOptions {
                storage: false,
                host: Some(false),
                projects: Some(false),
                guest: false,
            }
        } else {
            KeyOptions::default()
        }
    }

    /// How long sessions wait for a client, `None` without a limit.
    pub fn detached_limit(&self) -> Option<Duration> {
        match self.detached_secs {
            None => Some(crate::session::DEFAULT_DETACHED),
            Some(0) => None,
            Some(secs) => Some(Duration::from_secs(secs)),
        }
    }

    /// How long a signature in a sandbox waits for the client.
    pub fn sign_wait(&self) -> Duration {
        (self.sign_wait_secs).map_or(crate::sandboxes::DEFAULT_SIGN_WAIT, Duration::from_secs)
    }

    pub fn load(paths: &Paths) -> io::Result<Self> {
        match std::fs::read_to_string(paths.server_config()) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", paths.server_config().display()),
                )
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Changes `server.json` as JSON, so fields `edit` does not touch keep
    /// their values. The result must still be a valid config; otherwise the
    /// file stays as it was and the error says why.
    pub fn edit(
        paths: &Paths,
        edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
    ) -> io::Result<Self> {
        let path = paths.server_config();
        let mut value = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
            Err(error) => return Err(error),
        };
        let serde_json::Value::Object(map) = &mut value else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: not a JSON object", path.display()),
            ));
        };
        edit(map);
        let config: Self = serde_json::from_value(value.clone())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        crate::create_private_dir(&paths.dir)?;
        let partial = path.with_extension("partial");
        let mut text = serde_json::to_string_pretty(&value).map_err(io::Error::other)?;
        text.push('\n');
        std::fs::write(&partial, text)?;
        std::fs::rename(partial, path)?;
        Ok(config)
    }
}

pub struct Server {
    identity: Identity,
    paths: Paths,
    config: ServerConfig,
    vms: Option<Arc<VmManager>>,
    sessions: Arc<Sessions>,
    connections: AtomicUsize,
    /// Where [`Server::spawn`] listens, for [`Server::stop`].
    bound: Mutex<Option<SocketAddr>>,
    stopping: AtomicBool,
    /// Set once the accept loop has closed its listener.
    closed: AtomicBool,
    /// The sockets of the clients logged in now, by a number of their own.
    /// `None` once another server took over ([`Server::hand_over`]), which
    /// the clients then connect to.
    clients: Mutex<Option<HashMap<usize, TcpStream>>>,
    /// The sockets of the links to web servers that are connected now, so
    /// [`Server::stop`] can end them.
    links: Mutex<Vec<TcpStream>>,
    /// The URLs of the links that have a thread.
    linked: Mutex<std::collections::HashSet<String>>,
    /// Pre-handshake attempt limit per address, so unauthenticated callers
    /// cannot keep the post-quantum handshake busy.
    attempts: crate::rate::Attempts,
    /// Clients' sandboxes with this server's proxy, and the vault.
    sandboxes: Arc<crate::sandboxes::Sandboxes>,
    /// Pairing, logins and accounts ([`crate::enroll`]).
    enroll: Mutex<crate::enroll::Context>,
    /// The app's own project list, on a desktop that serves from the app.
    project_host: Mutex<Option<Arc<dyn projects::ProjectHost>>>,
}

impl Server {
    /// Loads or creates the host key and reads `server.json`.
    pub fn new(paths: Paths) -> io::Result<Arc<Self>> {
        let identity = paths.load_identity()?;
        let config = ServerConfig::load(&paths)?;
        Ok(Self::with_config(paths, identity, config))
    }

    /// A server for the `server.json` there is now, which goes on with the
    /// sessions, sandboxes and VMs of `old`. Call [`Self::hand_over`] on
    /// `old` before this one serves.
    pub fn succeeding(old: &Self) -> io::Result<Arc<Self>> {
        let paths = old.paths.clone();
        let identity = paths.load_identity()?;
        let config = ServerConfig::load(&paths)?;
        Ok(Self::build(paths, identity, config, Some(old)))
    }

    pub fn with_config(paths: Paths, identity: Identity, config: ServerConfig) -> Arc<Self> {
        Self::build(paths, identity, config, None)
    }

    fn build(
        paths: Paths,
        identity: Identity,
        config: ServerConfig,
        old: Option<&Self>,
    ) -> Arc<Self> {
        // Another vault needs new proxies, which the sandboxes that run
        // would not reach, so then everything starts over.
        let old = old.filter(|old| old.config.vault == config.vault);
        let vms = match old {
            Some(old) if old.config.firecracker == config.firecracker => old.vms.clone(),
            _ => config.firecracker.clone().map(VmManager::new),
        };
        let (sessions, sandboxes) = match old {
            Some(old) => {
                old.sessions.set_detached_limit(config.detached_limit());
                (old.sessions.clone(), old.sandboxes.clone())
            }
            None => (
                Sessions::new(config.detached_limit()),
                Self::new_sandboxes(&paths, &config),
            ),
        };
        sandboxes.set_sign_wait(config.sign_wait());
        let mut enroll = crate::enroll::Context::new(paths.clone(), identity.public().clone());
        enroll.login = config.login.clone();
        Arc::new(Self {
            identity,
            paths,
            config,
            vms,
            sessions,
            connections: AtomicUsize::new(0),
            bound: Mutex::new(None),
            stopping: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            clients: Mutex::new(Some(HashMap::new())),
            links: Mutex::default(),
            linked: Mutex::default(),
            attempts: crate::rate::Attempts::new(),
            sandboxes,
            enroll: Mutex::new(enroll),
            project_host: Mutex::new(None),
        })
    }

    fn new_sandboxes(paths: &Paths, config: &ServerConfig) -> Arc<crate::sandboxes::Sandboxes> {
        let vault = crate::vault::Vault::open(paths, config.vault.remote.as_deref())
            .map_err(|error| error.to_string());
        if let Err(error) = &vault {
            eprintln!("the vault did not open, so sandboxes get no proxy here: {error}");
        }
        // One directory per server, as an app that serves again, or a test,
        // runs one server after or beside another, and stopping one removes
        // its directory.
        static SERVERS: AtomicUsize = AtomicUsize::new(0);
        let sandbox_dir = crate::runtime_dir().join(format!(
            "sandboxes-{}-{}",
            std::process::id(),
            SERVERS.fetch_add(1, Ordering::Relaxed)
        ));
        // Sandboxes see neither this server's keys and vault nor its VMs.
        let hidden = vec![
            paths.keys_dir().to_path_buf(),
            paths.dir.clone(),
            paths.data.clone(),
        ];
        crate::sandboxes::Sandboxes::new(vault, sandbox_dir, paths.data.join("sandboxes"), hidden)
    }

    /// Marks this server as a desktop that serves from the app: it belongs
    /// to one person, and machines paired with it are theirs.
    pub fn set_personal(&self, personal: bool) {
        self.enroll.lock().unwrap().personal = personal;
    }

    /// The addresses this machine tells machines it pairs with.
    pub fn set_advertise(&self, addresses: Vec<String>) {
        self.enroll.lock().unwrap().advertise = addresses;
    }

    /// Called when a device joined or a project list changed.
    pub fn set_on_change(&self, on_change: crate::enroll::OnChange) {
        self.enroll.lock().unwrap().on_change = Some(on_change);
    }

    /// Lets clients list, add and remove the app's own projects.
    pub fn set_project_host(&self, host: Arc<dyn projects::ProjectHost>) {
        *self.project_host.lock().unwrap() = Some(host);
    }

    /// Makes a pairing code for `account` (see [`crate::enroll`]).
    pub fn invite(
        &self,
        account: &str,
        label: Option<&str>,
    ) -> Result<crate::enroll::Invite, String> {
        self.enroll.lock().unwrap().clone().invite(account, label)
    }

    pub fn public_key(&self) -> &PublicKey {
        self.identity.public()
    }

    /// Binds `address` and serves in a background thread. Also keeps a
    /// connection to every web server in `links.json`.
    pub fn spawn(self: &Arc<Self>, address: &str) -> io::Result<SocketAddr> {
        let listener = TcpListener::bind(address)?;
        let local = listener.local_addr()?;
        *self.bound.lock().unwrap() = Some(local);
        let server = self.clone();
        thread::spawn(move || server.serve(listener));
        let server = self.clone();
        thread::spawn(move || server.watch_links());
        Ok(local)
    }

    /// Starts a connection for every link in `links.json`, also for links
    /// added while the server runs, until the server stops.
    fn watch_links(self: Arc<Self>) {
        let mut reported = String::new();
        while !self.stopping.load(Ordering::SeqCst) {
            match link::load(&self.paths) {
                Ok(links) => {
                    for link in links {
                        let new = self.linked.lock().unwrap().insert(link.url.clone());
                        if new {
                            let server = self.clone();
                            thread::spawn(move || {
                                let url = link.url.clone();
                                server.clone().keep_link(link);
                                server.linked.lock().unwrap().remove(&url);
                            });
                        }
                    }
                }
                Err(error) if error.to_string() != reported => {
                    reported = error.to_string();
                    log(&format!("links: {reported}"));
                }
                Err(_) => {}
            }
            let until = Instant::now() + LINKS_RESCAN;
            while Instant::now() < until && !self.stopping.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(250));
            }
        }
    }

    /// Connects to the web server of `link` and serves it, again and again,
    /// until the server stops or the link is removed.
    fn keep_link(self: Arc<Self>, link: Link) {
        let mut misses = 0;
        let mut last_error = String::new();
        while !self.stopping.load(Ordering::SeqCst) {
            let started = Instant::now();
            match self.link_once(&link) {
                Ok(()) => last_error.clear(),
                // Say it once, not on every retry of a machine that is
                // offline for hours.
                Err(error) if error.to_string() != last_error => {
                    last_error = error.to_string();
                    log(&format!("link to {}: {last_error}", link.url));
                }
                Err(_) => {}
            }
            if started.elapsed() >= link::STABLE {
                misses = 0;
            }
            let until = Instant::now() + link::retry_after(misses);
            misses = misses.saturating_add(1);
            while Instant::now() < until {
                if self.stopping.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(250));
            }
            let still =
                link::load(&self.paths).is_ok_and(|links| links.iter().any(|l| l.url == link.url));
            if !still {
                return;
            }
        }
    }

    /// One connection to the web server of `link`, served until it ends.
    fn link_once(&self, link: &Link) -> io::Result<()> {
        let pinned = link.key()?;
        let stream = crate::client::tcp_connect(&link.address)?;
        stream.set_nodelay(true)?;
        crate::transport::keep_alive(&stream);
        stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let control = stream.try_clone()?;
        let deadline = handshake_deadline(&stream)?;
        let session = handshake::client(stream, &self.identity, |key| {
            if *key == pinned {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "the key of {} changed to {}; link again if that was on purpose",
                        link.url,
                        key.fingerprint()
                    ),
                ))
            }
        })?;
        drop(deadline);
        control.set_read_timeout(None)?;
        if let Ok(clone) = control.try_clone() {
            self.links.lock().unwrap().push(clone);
        }
        log(&format!("linked to {}", link.url));
        // The web server opens channels like a client: its terminals are
        // sessions of its key. `web_links_vm_only` limits it to VMs.
        let options = self.config.link_options();
        if !self.config.web_links_vm_only {
            log(&format!(
                "serving the web link {} with host access; set web_links_vm_only in {} \
                 to restrict it to VMs",
                link.url,
                self.paths.server_config().display()
            ));
        }
        let backend = ConnectionBackend {
            server: self,
            client: session.peer.clone(),
            options,
            account: None,
            enroll: self.enroll.lock().unwrap().clone(),
        };
        let result =
            mux::serve_closing(session.reader, session.writer, &backend, closer(&control)?);
        if let Ok(local) = control.local_addr() {
            self.links
                .lock()
                .unwrap()
                .retain(|s| s.local_addr().ok() != Some(local));
        }
        result
    }

    /// Tells a connection from an address over its attempt limit why it ends
    /// ([`handshake::BUSY`]), on a short-lived thread, and logs the first such
    /// refusal of each minute. At most [`MAX_TURNING_AWAY`] run at once; past
    /// that a connection just closes, so the refusals cost the server little.
    fn turn_away(stream: TcpStream, ip: std::net::IpAddr, wait: Duration) {
        static TURNING_AWAY: AtomicUsize = AtomicUsize::new(0);
        static LOGGED: Mutex<Option<Instant>> = Mutex::new(None);
        {
            let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
            if logged.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
                *logged = Some(Instant::now());
                log(&format!(
                    "turning away connections from {ip}: too many attempts this minute"
                ));
            }
        }
        if TURNING_AWAY.fetch_add(1, Ordering::SeqCst) >= Self::MAX_TURNING_AWAY {
            TURNING_AWAY.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        thread::spawn(move || {
            use std::io::Read;
            // Reads the client's hello first: closing with it unread would
            // reset the connection, and the client would lose the answer.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let mut hello = [0u8; 4096];
            let _ = (&stream).read(&mut hello);
            // The seconds until the address may try again follow the words.
            let mut answer = handshake::BUSY.to_vec();
            answer.extend_from_slice(format!(" {}", wait.as_secs() + 1).as_bytes());
            let mut plain = crate::transport::Plain(&stream);
            let _ = crate::transport::FrameWrite::write_frame(&mut plain, &answer);
            let _ = stream.shutdown(Shutdown::Write);
            let _ = (&stream).read(&mut hello);
            TURNING_AWAY.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// Connections [`turn_away`] answers at once.
    const MAX_TURNING_AWAY: usize = 16;

    /// Accepts connections until the listener fails or [`Server::stop`].
    pub fn serve(self: Arc<Self>, listener: TcpListener) {
        for stream in listener.incoming() {
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            // Refuse addresses that hammer the port before any handshake
            // work is spent on them.
            if let Some(ip) = stream.peer_addr().ok().map(|a| a.ip())
                && !self.attempts.allow(ip)
            {
                Self::turn_away(stream, ip, self.attempts.retry_after(ip));
                continue;
            }
            if self.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                self.connections.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let server = self.clone();
            thread::spawn(move || {
                let peer = stream.peer_addr().ok();
                if let Err(error) = server.connection(stream) {
                    log(&format!(
                        "connection from {}: {error}",
                        peer.map(|p| p.to_string()).unwrap_or_default()
                    ));
                }
                server.connections.fetch_sub(1, Ordering::SeqCst);
            });
        }
        drop(listener);
        self.closed.store(true, Ordering::SeqCst);
    }

    fn connection(&self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        crate::transport::keep_alive(&stream);
        stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        // Clones share the socket, so this one clears the timeout for both
        // halves after the handshake.
        let control = stream.try_clone()?;
        let deadline = handshake_deadline(&stream)?;
        let authorized_keys = self.paths.authorized_keys();
        let enroll = self.enroll.lock().unwrap().clone();
        let accounts_path = self.paths.accounts();
        let mut account = None;
        let session = handshake::server(stream, &self.identity, |key| {
            if let Some(options) = keys::authorized(&authorized_keys, key)? {
                account = (crate::accounts::Accounts::load(&accounts_path).ok())
                    .and_then(|a| a.of_key(key).map(|a| a.id.clone()));
                return Ok(Some(options));
            }
            if let Ok(accounts) = crate::accounts::Accounts::load(&accounts_path)
                && let Some(found) = accounts.of_key(key)
            {
                account = Some(found.id.clone());
                return Ok(Some(crate::accounts::Accounts::options(found)));
            }
            // A key nobody knows may only pair or log in, and only while
            // a code waits or single sign-on is on.
            Ok(enroll.accepts_guests().then(|| KeyOptions {
                guest: true,
                ..KeyOptions::default()
            }))
        })?;
        drop(deadline);
        control.set_read_timeout(None)?;
        // A login with an authorized key does not count against the
        // address, so `exec --direct` can run many commands a minute.
        if !session.options.guest
            && let Ok(peer) = control.peer_addr()
        {
            self.attempts.forgive(peer.ip());
        }
        // A guest has long enough to pair or log in, and no longer, so
        // guests cannot hold the connection slots.
        let _guest = if session.options.guest {
            let expired = control.try_clone()?;
            Some(crate::transport::deadline(GUEST_TIMEOUT, move || {
                let _ = expired.shutdown(Shutdown::Both);
            }))
        } else {
            None
        };
        let backend = ConnectionBackend {
            server: self,
            client: session.peer.clone(),
            options: session.options,
            account,
            enroll,
        };
        static CLIENTS: AtomicUsize = AtomicUsize::new(0);
        let number = CLIENTS.fetch_add(1, Ordering::Relaxed);
        match self.clients.lock().unwrap().as_mut() {
            Some(clients) => clients.insert(number, control.try_clone()?),
            None => return Err(io::Error::other("another server took over")),
        };
        let close = closer(&control);
        let result =
            close.and_then(|c| mux::serve_closing(session.reader, session.writer, &backend, c));
        if let Some(clients) = self.clients.lock().unwrap().as_mut() {
            clients.remove(&number);
        }
        result
    }

    /// Drops the connections of all clients and accepts no login after.
    fn drop_clients(&self) {
        let clients = self.clients.lock().unwrap().take();
        for client in clients.into_iter().flatten() {
            let _ = client.1.shutdown(Shutdown::Both);
        }
    }

    /// Ends sessions and stops VMs. Call before the process exits. Clients
    /// lose their connection first, so their terminals wait for the server
    /// and start again there instead of closing as if their program had
    /// exited.
    pub fn shutdown(&self) {
        self.drop_clients();
        self.sessions.stop_all();
        self.sandboxes.stop();
        if let Some(vms) = &self.vms {
            vms.stop_all();
        }
    }

    /// Stops accepting connections on the address [`Server::spawn`] bound,
    /// waits until the port is free, drops the clients, and ends sessions
    /// and VMs.
    pub fn stop(&self) {
        self.stop_accepting();
        self.shutdown();
    }

    /// Stops like [`Self::stop`], but leaves what `next`, made with
    /// [`Self::succeeding`], goes on with. Clients lose their connection and
    /// find `next` when they connect again. Sessions end where the new
    /// configuration no longer allows them, and those in VMs when the VMs'
    /// settings changed.
    pub fn hand_over(&self, next: &Self) {
        self.stop_accepting();
        self.drop_clients();
        if !Arc::ptr_eq(&self.sessions, &next.sessions) {
            self.shutdown();
            return;
        }
        let no_host = self.config.offer_host && !next.config.offer_host;
        let web: Vec<String> = if next.config.web_links_vm_only {
            (link::load(&self.paths).unwrap_or_default().iter())
                .filter_map(|link| Some(link.key().ok()?.short_id()))
                .collect()
        } else {
            Vec::new()
        };
        let same_vms = match (&self.vms, &next.vms) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (old, _) => old.is_none(),
        };
        (self.sessions).end_where(|owner, vm| {
            if vm.is_empty() {
                no_host || web.iter().any(|key| key == owner)
            } else {
                !same_vms
            }
        });
        if let Some(vms) = self.vms.as_ref().filter(|_| !same_vms) {
            vms.stop_all();
        }
    }

    fn stop_accepting(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        for link in self.links.lock().unwrap().drain(..) {
            let _ = link.shutdown(Shutdown::Both);
        }
        if let Some(mut bound) = self.bound.lock().unwrap().take() {
            // Wake the accept loop so it sees the flag.
            if bound.ip().is_unspecified() {
                bound.set_ip(if bound.is_ipv4() {
                    std::net::Ipv4Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                });
            }
            let _ = TcpStream::connect_timeout(&bound, Duration::from_secs(1));
            // The port is free again once the loop dropped the listener, so
            // a new server can bind it right after this returns.
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !self.closed.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

struct ConnectionBackend<'a> {
    server: &'a Server,
    client: PublicKey,
    options: KeyOptions,
    /// The account the key is a device of.
    account: Option<String>,
    enroll: crate::enroll::Context,
}

impl Backend for ConnectionBackend<'_> {
    fn open(&self, id: u32, spec: &OpenSpec, out: Outbox) -> Result<Box<dyn Channel>, String> {
        let plain = !spec.shell && spec.vm.is_empty();
        if plain && spec.program == crate::enroll::PAIR {
            return Ok(self
                .enroll
                .open_pair(id, spec.args.clone(), self.client.clone(), out));
        }
        if plain && spec.program == crate::enroll::LOGIN {
            return Ok(self
                .enroll
                .open_login(id, spec.args.clone(), self.client.clone(), out));
        }
        if self.options.guest {
            return Err("this key is not allowed here yet: pair it with a code or log in".into());
        }
        if plain && spec.program == crate::enroll::ACCOUNT && !self.options.storage {
            return Ok(self.enroll.open_account(
                id,
                spec.args.clone(),
                self.client.clone(),
                self.options.vm_only(),
                out,
            ));
        }
        // Signing and the SSH agent for a terminal on this host or in a
        // VM, which the client asks for among its variables (see
        // `sandboxes/forward.rs`).
        let forwarded;
        let spec = if !self.options.storage
            && spec
                .vars
                .iter()
                .any(|(key, _)| key == crate::sandboxes::FORWARD_VAR)
            && self.may_run(&spec.vm).is_ok()
        {
            let owner = self.owner();
            forwarded = if spec.vm.is_empty() {
                self.server.sandboxes.forward(&owner, spec)
            } else {
                self.server.sandboxes.forward_vm(&owner, spec)
            };
            &forwarded
        } else {
            spec
        };
        let special = !spec.shell && spec.vm.is_empty();
        if self.options.storage {
            // Another server's key: its own vault entries, nothing else.
            if special && spec.program == crate::vault::PROGRAM {
                return self.vault(id, spec, out);
            }
            return Err("this key may only keep vault entries here (storage)".into());
        }
        if special && spec.program == crate::vault::PROGRAM {
            self.may_run("")?;
            return self.vault(id, spec, out);
        }
        if special && spec.program == crate::sandboxes::PROGRAM {
            self.may_run("")?;
            return Ok(self.server.sandboxes.open(id, self.owner(), out));
        }
        if special && spec.program == crate::sandboxes::EVENTS {
            self.may_run("")?;
            return Ok(self.server.sandboxes.events(id, &self.owner(), out));
        }
        if !spec.shell && spec.program == projects::PROGRAM && spec.vm.is_empty() {
            return self.projects(id, &spec.args, out);
        }
        if special && spec.program == projects::CALL_PROGRAM {
            self.may_run("")?;
            let host = self.app().ok_or("this server has no app")?;
            return Ok(projects::open_call(id, host, out));
        }
        if !spec.shell && spec.program == crate::jump::PROGRAM && spec.vm.is_empty() {
            self.may_run("")?;
            if !self.server.config.allow_jump {
                return Err("this server connects nowhere onwards (allow_jump is false)".into());
            }
            return crate::jump::open(id, spec, out);
        }
        if !spec.shell && spec.program == LIST_PROGRAM && spec.vm.is_empty() {
            let owner = self.owner();
            return Ok(self.server.sessions.open_list(&owner, id, out));
        }
        if !spec.session.is_empty() && (spec.pty.is_some() || spec.program == END_PROGRAM) {
            // An attach reaches the session's program, so the key must
            // still be allowed where it runs: the session only attaches
            // to opens for its own VM name. Ending one needs no access.
            if spec.shell || spec.program != END_PROGRAM {
                self.may_run(&spec.vm)?;
            }
            return self
                .server
                .sessions
                .open(&self.owner(), id, spec, out, |spec, out| {
                    self.start(0, spec, out)
                });
        }
        if !spec.shell && !spec.session.is_empty() && spec.program == crate::relay::PROGRAM {
            self.may_run(&spec.vm)?;
            return (self.server.sessions).open_relay(&self.owner(), id, spec, out, |spec, out| {
                self.start(0, spec, out)
            });
        }
        self.start(id, spec, out)
    }
}

impl ConnectionBackend<'_> {
    /// Answers a [`crate::vault::PROGRAM`] open.
    fn vault(&self, id: u32, spec: &OpenSpec, out: Outbox) -> Result<Box<dyn Channel>, String> {
        let vault = self.server.sandboxes.vault()?;
        let caller = crate::vault::Caller {
            owner: self.owner(),
            storage: self.options.storage,
        };
        let sandboxes = Arc::downgrade(&self.server.sandboxes);
        let on_change = Arc::new(move |owner: &str, kind, scope: &str, name: &str| {
            if let Some(sandboxes) = sandboxes.upgrade() {
                sandboxes.changed(owner, kind, scope, name);
            }
        });
        Ok(crate::vault::open(
            id,
            spec.args.clone(),
            caller,
            vault,
            on_change,
            out,
        ))
    }

    /// What sessions, vault entries, sandboxes and projects are kept
    /// under: the account, so all devices of one person share them, else
    /// the key.
    fn owner(&self) -> String {
        match &self.account {
            Some(account) => format!("acct-{account}"),
            None => self.client.short_id(),
        }
    }

    /// Answers a [`projects::PROGRAM`] open: the list without arguments,
    /// `add NAME ROOT VCS`, `configure ROOT JSON` and `remove ROOT`. A key that may not run
    /// commands on the host learns nothing about it.
    fn projects(&self, id: u32, args: &[String], out: Outbox) -> Result<Box<dyn Channel>, String> {
        if !self.server.config.projects_for(&self.options) {
            return Err("this server shares no projects".into());
        }
        let host = self.server.project_host.lock().unwrap().clone();
        let registry = projects::Registry::new(self.server.paths.project_registry());
        let owner = self.owner();
        let changed = || {
            if let Some(on_change) = &self.enroll.on_change {
                on_change(crate::enroll::Change::Projects);
            }
        };
        match args.first().map(String::as_str) {
            None => {
                // The app's projects are the owner's; a key without an
                // account sees them as before accounts.
                let mut shared = if self.enroll.personal || self.account.is_none() {
                    match &host {
                        Some(host) => host.list(),
                        None => projects::list(&self.server.paths.app_state()),
                    }
                } else {
                    Vec::new()
                };
                for project in registry.list(&owner) {
                    if !shared.iter().any(|p| p.root == project.root) {
                        shared.push(project);
                    }
                }
                Ok(projects::open(id, &shared, out))
            }
            Some("add") if args.len() == 4 => {
                let project = projects::check(&args[1], &args[2], &args[3])?;
                match &host {
                    Some(host) if self.enroll.personal => host.add(project)?,
                    _ => registry.add(&owner, project).map_err(|e| e.to_string())?,
                }
                changed();
                Ok(crate::enroll::answer(id, out, |_| Ok(Vec::new())))
            }
            Some("configure") if args.len() == 3 => {
                let root = std::path::Path::new(&args[1]);
                let config: projects::ProjectConfig =
                    serde_json::from_str(&args[2]).map_err(|e| e.to_string())?;
                config.check()?;
                let known = match &host {
                    Some(host) if self.enroll.personal => host.configure(root, config)?,
                    _ => (registry.configure(&owner, root, config)).map_err(|e| e.to_string())?,
                };
                if !known {
                    return Err(format!("{} is no project here", root.display()));
                }
                changed();
                Ok(crate::enroll::answer(id, out, |_| Ok(Vec::new())))
            }
            Some("remove") if args.len() == 2 => {
                let root = std::path::PathBuf::from(&args[1]);
                let mut removed = registry.remove(&owner, &root).map_err(|e| e.to_string())?;
                if let Some(host) = &host
                    && self.enroll.personal
                {
                    removed |= host.remove(&root)?;
                }
                if removed {
                    changed();
                }
                Ok(crate::enroll::answer(id, out, |_| Ok(Vec::new())))
            }
            _ => Err("usage: [add NAME ROOT VCS | configure ROOT JSON | remove ROOT]".into()),
        }
    }

    /// Whether this key may run commands in `vm`, or on the host when it
    /// is empty.
    fn may_run(&self, vm: &str) -> Result<(), String> {
        if vm.is_empty() {
            if self.options.vm_only() {
                return Err("this key may only use VMs; add ?vm=<name>".into());
            }
            if !self.server.config.host_for(&self.options) {
                return Err("this server only offers VMs; add ?vm=<name>".into());
            }
        } else if self.server.vms.is_none() {
            return Err("this server does not offer VMs".into());
        }
        Ok(())
    }

    /// The app that serves, for a key that is its owner's.
    fn app(&self) -> Option<Arc<dyn projects::ProjectHost>> {
        (self.server.project_host.lock().unwrap().clone())
            .filter(|_| self.enroll.personal || self.account.is_none())
    }

    /// Runs the command of a [`cmdterm_env::HOSTED_SANDBOX_PROGRAM`] open
    /// in the sandbox the serving app gives its own terminals.
    fn start_hosted(
        &self,
        id: u32,
        spec: &OpenSpec,
        out: Outbox,
    ) -> Result<Box<dyn Channel>, String> {
        let host = (self.app()).ok_or("this server starts no sandboxes of its own")?;
        let [ask, program, args @ ..] = spec.args.as_slice() else {
            return Err("usage: SANDBOX COMMAND [ARG]...".into());
        };
        let ask: cmdterm_env::HostedSandbox =
            serde_json::from_str(ask).map_err(|e| format!("no sandbox: {e}"))?;
        let mut spec = OpenSpec {
            program: program.clone(),
            args: args.to_vec(),
            ..spec.clone()
        };
        let sandboxes = Arc::clone(&self.server.sandboxes);
        let owner = self.owner();
        Ok(exec::defer(id, spec.pty.is_some(), out, move |out| {
            fill_vars(Some(&*host), &mut spec)?;
            let run = host.sandbox(&ask)?;
            let project = ask.project.to_string_lossy().into_owned();
            let mut sockets = ask.sockets;
            if ask.sign {
                match sandboxes.sandbox_sign(&owner, &project) {
                    Ok(socket) => {
                        let proxy = format!("{}{}", cmdterm_env::SIGN_SOCKET, socket.display());
                        spec.vars.push((cmdterm_env::SIGN_PROXY_VAR.into(), proxy));
                        sockets.push(socket);
                    }
                    Err(error) => log(&format!("signing for sandboxes: {error}")),
                }
            }
            if let Some((questions, scope)) = run.questions {
                sandboxes.share_questions(&owner, &questions, scope, project);
            }
            if spec.cwd.is_empty() {
                spec.cwd = ask.worktree.to_string_lossy().into_owned();
            }
            exec::open_in(id, &spec, out, &run.env, &sockets, run.keep)
        }))
    }

    /// Starts `spec` on the host or in its VM.
    fn start(&self, id: u32, spec: &OpenSpec, out: Outbox) -> Result<Box<dyn Channel>, String> {
        self.may_run(&spec.vm)?;
        if spec.vm.is_empty() && !spec.shell && spec.program == cmdterm_env::HOSTED_SANDBOX_PROGRAM
        {
            return self.start_hosted(id, spec, out);
        }
        match &self.server.vms {
            Some(vms) if !spec.vm.is_empty() => {
                let owner = self.owner();
                // The guest reaches the forwards `open` started for it.
                let booted = spec
                    .vars
                    .iter()
                    .any(|(key, _)| key == GUEST_FORWARD_VAR)
                    .then(|| {
                        let sandboxes = Arc::clone(&self.server.sandboxes);
                        let owner = owner.clone();
                        Box::new(move |socket: &Path| sandboxes.relay_vm(&owner, socket))
                            as crate::vm::Booted
                    });
                Ok(VmChannel::open(vms.clone(), owner, id, spec, out, booted))
            }
            // The app that keeps the project's variables may take a while.
            _ if spec.vars.iter().any(|(key, _)| key == PROJECT_VARS_VAR) => {
                let (host, mut spec) = (self.app(), spec.clone());
                Ok(exec::defer(id, spec.pty.is_some(), out, move |out| {
                    fill_vars(host.as_deref(), &mut spec)?;
                    exec::open_local(id, &spec, out)
                }))
            }
            _ => exec::open_local(id, spec, out),
        }
    }
}

/// Puts the variables of the project that `spec` names in
/// [`PROJECT_VARS_VAR`] in its place, before its own, which win.
fn fill_vars(host: Option<&dyn projects::ProjectHost>, spec: &mut OpenSpec) -> Result<(), String> {
    let Some(ask) = ProjectVars::take(&mut spec.vars) else {
        return Ok(());
    };
    let vars = match host {
        Some(host) => host.vars(&ask?)?,
        None => Vec::new(),
    };
    spec.vars.splice(0..0, vars);
    Ok(())
}

/// Shuts `stream` down when the handshake is not done in time.
fn handshake_deadline(stream: &TcpStream) -> io::Result<crate::transport::Deadline> {
    let expired = stream.try_clone()?;
    Ok(crate::transport::deadline(HANDSHAKE_TIMEOUT, move || {
        let _ = expired.shutdown(Shutdown::Both);
    }))
}

/// Shuts the connection of `stream` down, for [`mux::serve_closing`].
fn closer(stream: &TcpStream) -> io::Result<impl FnOnce() + Send + 'static> {
    let stream = stream.try_clone()?;
    Ok(move || {
        let _ = stream.shutdown(Shutdown::Both);
    })
}

pub(crate) fn log(message: &str) {
    eprintln!("scriptschnell-term-remote: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_links_get_host_access_unless_vm_only_is_set() {
        let mut config = ServerConfig::default();
        assert!(config.host_for(&config.link_options()));
        config.web_links_vm_only = true;
        let options = config.link_options();
        assert!(options.vm_only());
        assert!(
            !config.host_for(&options),
            "a vm-only web link gets no host"
        );
        assert!(!config.projects_for(&options), "and shares no projects");
    }
}
