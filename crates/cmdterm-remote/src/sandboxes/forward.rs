//! Signing and the SSH agent for terminals on this server's own host, as
//! opposed to in its sandboxes, which reach the client through their
//! proxy.
//!
//! The app asks for them per terminal with [`FORWARD_VAR`] among the
//! variables of the open: `sign` for commit and tag signatures, `agent` for
//! the SSH agent, or both, comma-separated. Servers from before pass the
//! variable on and change nothing else. This server then takes the variable
//! out and adds, per client key:
//!
//! - for `sign`, `gpg.program` and `gpg.ssh.program` set to the proxy
//!   bridge through `GIT_CONFIG_COUNT`, and [`cmdterm_env::SIGN_PROXY_VAR`]
//!   naming a proxy of the key's own on this server's loopback. That proxy
//!   allows no host; it hands every signature to the key's clients as
//!   sandboxes' proxies do, and waits for them as long, also while none is
//!   connected.
//! - for `agent`, `SSH_AUTH_SOCK` naming the key's filtering agent
//!   ([`cmdterm_env::ssh_agent`]), a socket readable by this user only.
//!   The list of keys comes from a connected client, or from the last list
//!   one gave. A login waits up to two minutes for a connected client and
//!   fails at once without one; an `ssh-keygen -Y sign` signature waits as
//!   long as a commit's.
//!
//! Terminals in the key's VMs get the same proxy and agent through the
//! VM's vsock device: [`Sandboxes::forward_vm`] asks the guest agent for
//! them with [`GUEST_FORWARD_VAR`], and [`Sandboxes::relay_vm`]
//! listens where Firecracker connects the guest's connections to the host
//! (see `guest.rs`).
//!
//! A command in a sandbox of the serving app gets the same signing proxy
//! when its [`cmdterm_env::HostedSandbox::sign`] says so, through a Unix
//! socket per project that the sandbox may reach
//! ([`Sandboxes::sandbox_sign`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
use std::sync::Weak;
use std::time::Duration;

use cmdterm_env::NetworkProxy;
#[cfg(unix)]
use cmdterm_env::ssh_agent::{self, Purpose, Request};

#[cfg(unix)]
use super::Hub;
use super::{Sandboxes, SignJob};
use crate::proto::OpenSpec;

/// The variable through which the app asks for signing and the SSH agent.
pub const FORWARD_VAR: &str = "CMDTERM_REMOTE_FORWARD";
/// The variable through which this server asks a VM's guest agent for
/// them, see `guest.rs`.
pub const GUEST_FORWARD_VAR: &str = "CMDTERM_GUEST_FORWARD";

/// How long the list of keys waits for a connected client.
#[cfg(unix)]
const IDENTITIES_WAIT: Duration = Duration::from_secs(15);
/// How long a login's signature waits for a connected client, which asks
/// its user.
#[cfg(unix)]
const LOGIN_WAIT: Duration = Duration::from_secs(120);

/// What a terminal asks for with [`FORWARD_VAR`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Forwards {
    pub sign: bool,
    pub agent: bool,
}

impl Forwards {
    /// What `value` asks for.
    pub fn parse(value: &str) -> Self {
        let mut forwards = Self::default();
        for word in value.split(',').map(str::trim) {
            match word {
                "sign" => forwards.sign = true,
                "agent" => forwards.agent = true,
                _ => {}
            }
        }
        forwards
    }

    /// The variable's value, `None` when it asks for nothing.
    pub fn value(self) -> Option<String> {
        let words: Vec<&str> = [(self.sign, "sign"), (self.agent, "agent")]
            .into_iter()
            .filter_map(|(on, word)| on.then_some(word))
            .collect();
        (!words.is_empty()).then(|| words.join(","))
    }

    /// What the variables of `spec` ask for.
    pub fn of(spec: &OpenSpec) -> Self {
        (spec.vars.iter().rev())
            .find(|(key, _)| key == FORWARD_VAR)
            .map(|(_, value)| Self::parse(value))
            .unwrap_or_default()
    }
}

/// One client key's signing proxy and SSH agent on this server.
#[derive(Default)]
pub(super) struct HostForward {
    /// The proxy and its URL.
    sign: Option<(NetworkProxy, String)>,
    /// The program git runs as `gpg` on the host.
    bridge: Option<String>,
    // Windows servers have no agent socket.
    #[cfg_attr(not(unix), allow(dead_code))]
    agent: Option<PathBuf>,
    /// The projects whose sandboxes sign through a socket of their own.
    sandboxed: std::collections::HashSet<String>,
    /// The sockets of the key's VMs that reach the proxy and the agent.
    #[cfg(unix)]
    vm_relays: std::collections::HashSet<PathBuf>,
}

impl Sandboxes {
    /// `spec` with the variables of the signing and agent forwards it asks
    /// for in place of [`FORWARD_VAR`], see the module docs. A forward that
    /// cannot start is left out, with a note on the server's stderr.
    pub fn forward(&self, owner: &str, spec: &OpenSpec) -> OpenSpec {
        let wanted = Forwards::of(spec);
        let mut spec = spec.clone();
        spec.vars.retain(|(key, _)| key != FORWARD_VAR);
        if wanted.sign {
            match self.host_sign(owner) {
                Ok(vars) => add_git_config(&mut spec.vars, vars),
                Err(error) => crate::server::log(&format!("signing for host terminals: {error}")),
            }
        }
        if wanted.agent {
            match self.host_agent(owner) {
                Ok(path) => spec
                    .vars
                    .push(("SSH_AUTH_SOCK".into(), path.to_string_lossy().into_owned())),
                Err(error) => crate::server::log(&format!("SSH agent for host terminals: {error}")),
            }
        }
        spec
    }

    /// `spec` for a terminal in a VM of `owner`: [`FORWARD_VAR`] becomes
    /// [`GUEST_FORWARD_VAR`] with the forwards that started, and
    /// the signing proxy's URL, which the guest agent points at a port of
    /// its own. [`Self::relay_vm`] then connects the guest to them.
    pub fn forward_vm(&self, owner: &str, spec: &OpenSpec) -> OpenSpec {
        let wanted = Forwards::of(spec);
        let mut spec = spec.clone();
        spec.vars.retain(|(key, _)| key != FORWARD_VAR);
        let mut started = Forwards::default();
        if wanted.sign {
            match self.sign_proxy(owner) {
                Ok(url) => {
                    spec.vars.push((cmdterm_env::SIGN_PROXY_VAR.into(), url));
                    started.sign = true;
                }
                Err(error) => crate::server::log(&format!("signing for VM terminals: {error}")),
            }
        }
        if wanted.agent {
            match self.host_agent(owner) {
                Ok(_) => started.agent = true,
                Err(error) => crate::server::log(&format!("SSH agent for VM terminals: {error}")),
            }
        }
        if let Some(value) = started.value() {
            spec.vars.push((GUEST_FORWARD_VAR.into(), value));
        }
        spec
    }

    /// Listens for the connections of a VM of `owner`, whose vsock socket
    /// is `socket`, to the signing proxy and the agent the key has, once
    /// per socket. A VM's directory is private to this user.
    #[cfg(unix)]
    pub fn relay_vm(&self, owner: &str, socket: &Path) {
        use crate::guest::{AGENT_PORT, SIGN_PORT, port_path, splice};
        let mut forwards = self.forwards.lock().unwrap_or_else(|e| e.into_inner());
        let Some(forward) = forwards.get_mut(owner) else {
            return;
        };
        let proxy = (forward.sign.as_ref()).map(|(proxy, _)| proxy.endpoint().port);
        let targets = [
            (SIGN_PORT, proxy.map(Target::Proxy)),
            (AGENT_PORT, forward.agent.clone().map(Target::Agent)),
        ];
        for (port, target) in targets {
            let Some(target) = target else {
                continue;
            };
            let path = port_path(socket, port);
            if forward.vm_relays.contains(&path) && path.exists() {
                continue;
            }
            let _ = std::fs::remove_file(&path);
            let listener = match std::os::unix::net::UnixListener::bind(&path) {
                Ok(listener) => listener,
                Err(error) => {
                    crate::server::log(&format!("{}: {error}", path.display()));
                    continue;
                }
            };
            let _ = crate::sys::set_mode(&path, 0o600);
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    match &target {
                        Target::Proxy(port) => {
                            if let Ok(upstream) = std::net::TcpStream::connect(("127.0.0.1", *port))
                            {
                                splice(stream, upstream);
                            }
                        }
                        Target::Agent(path) => {
                            if let Ok(upstream) = std::os::unix::net::UnixStream::connect(path) {
                                splice(stream, upstream);
                            }
                        }
                    }
                }
            });
            forward.vm_relays.insert(path);
        }
    }

    #[cfg(not(unix))]
    pub fn relay_vm(&self, _owner: &str, _socket: &Path) {}

    /// The directory of `owner`'s sockets, readable by this user only.
    fn owner_dir(&self, owner: &str) -> Result<PathBuf, String> {
        if owner.is_empty() || owner.contains(['/', '\\', '.']) {
            return Err("a bad key id".into());
        }
        let dir = self.dir.join(owner);
        crate::create_private_dir(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    /// The variables of `owner`'s signing proxy, started the first time,
    /// with the bridge as git's signing programs.
    fn host_sign(&self, owner: &str) -> Result<Vec<(String, String)>, String> {
        let url = self.sign_proxy(owner)?;
        let mut forwards = self.forwards.lock().unwrap_or_else(|e| e.into_inner());
        let forward = forwards.entry(owner.to_owned()).or_default();
        let program = match &forward.bridge {
            Some(program) => program.clone(),
            None => {
                let bridge = (self.bridge.clone())
                    .or_else(cmdterm_env::proxy_bridge_command)
                    .ok_or("this server has no proxy bridge (scriptschnell-term-proxy-bridge)")?;
                let program = bridge_program(&self.owner_dir(owner)?, &bridge)?;
                forward.bridge = Some(program.clone());
                program
            }
        };
        Ok(vec![
            ("gpg.program".to_owned(), program.clone()),
            ("gpg.ssh.program".to_owned(), program),
            (cmdterm_env::SIGN_PROXY_VAR.to_owned(), url),
        ])
    }

    /// The URL of `owner`'s signing proxy, started the first time.
    fn sign_proxy(&self, owner: &str) -> Result<String, String> {
        let mut forwards = self.forwards.lock().unwrap_or_else(|e| e.into_inner());
        let forward = forwards.entry(owner.to_owned()).or_default();
        if let Some((_, url)) = &forward.sign {
            return Ok(url.clone());
        }
        let dir = self.owner_dir(owner)?;
        let proxy = NetworkProxy::start(&dir.join("sign.sock"), Vec::new())
            .map_err(|e| format!("cannot start the proxy: {e}"))?;
        let hub = Arc::downgrade(&self.hub(owner));
        let wait = Duration::from_secs(self.sign_wait.load(std::sync::atomic::Ordering::Relaxed));
        proxy.set_remote_signer(Some(Arc::new(move |job: &SignJob, scope: Option<&str>| {
            let output = hub.upgrade().and_then(|hub| hub.sign(job, scope, wait));
            // This proxy has no guard, so a sandbox, which alone has a
            // scope, must never sign with this machine's keys here.
            output.or_else(|| {
                scope?;
                Some(job.refusal(
                    "cmdterm sandbox: signing: no connected device of yours signs. Update \
                     scriptschnell-term on the machine this terminal was opened on.\n",
                ))
            })
        })));
        let endpoint = proxy.endpoint();
        let token = endpoint.token.as_ref().ok_or("the proxy has no token")?;
        let url = token.url(endpoint.port);
        forward.sign = Some((proxy, url.clone()));
        Ok(url)
    }

    /// The Unix socket of `owner`'s signing proxy for sandboxes of
    /// `project`, which the questions on the client name.
    pub(crate) fn sandbox_sign(&self, owner: &str, project: &str) -> Result<PathBuf, String> {
        self.sign_proxy(owner)?;
        let dir = self.owner_dir(owner)?;
        let scope = format!("app:{project}");
        (self.hub(owner).projects.lock())
            .unwrap_or_else(|e| e.into_inner())
            .insert(scope.clone(), project.to_owned());
        let mut forwards = self.forwards.lock().unwrap_or_else(|e| e.into_inner());
        let forward = forwards.entry(owner.to_owned()).or_default();
        forward.sandboxed.insert(scope.clone());
        let socket = dir.join(format!("sign-{}.sock", forward.sandboxed.len()));
        let (proxy, _) = forward.sign.as_ref().ok_or("the signing proxy stopped")?;
        // One it has for the scope already keeps its socket.
        let endpoint = (proxy.endpoint_for(&scope, &socket)).map_err(|e| e.to_string())?;
        Ok(endpoint.socket)
    }

    /// The socket of `owner`'s SSH agent, started the first time.
    #[cfg(unix)]
    fn host_agent(&self, owner: &str) -> Result<PathBuf, String> {
        let mut forwards = self.forwards.lock().unwrap_or_else(|e| e.into_inner());
        let forward = forwards.entry(owner.to_owned()).or_default();
        if let Some(path) = &forward.agent {
            return Ok(path.clone());
        }
        let path = self.owner_dir(owner)?.join("agent.sock");
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let hub = Arc::downgrade(&self.hub(owner));
        let wait = Duration::from_secs(self.sign_wait.load(std::sync::atomic::Ordering::Relaxed));
        std::thread::spawn(move || serve_agent(&listener, &hub, wait));
        forward.agent = Some(path.clone());
        Ok(path)
    }

    #[cfg(not(unix))]
    fn host_agent(&self, _owner: &str) -> Result<PathBuf, String> {
        Err("Unix sockets are not supported on Windows".into())
    }
}

/// Where a VM's connections to the host go.
#[cfg(unix)]
enum Target {
    /// The signing proxy's loopback port.
    Proxy(u16),
    /// The agent's socket.
    Agent(PathBuf),
}

/// The program git runs as `gpg` and `ssh-keygen`: the bridge when it is
/// a program of its own, else a script in `dir` that runs `bridge`.
pub(crate) fn bridge_program(dir: &Path, bridge: &[String]) -> Result<String, String> {
    match bridge {
        [program] => Ok(program.clone()),
        [] => Err("the proxy bridge has no program".into()),
        words => {
            let quote = |word: &String| format!("'{}'", word.replace('\'', "'\\''"));
            let line: Vec<String> = words.iter().map(quote).collect();
            let script = format!("#!/bin/sh\nexec {} \"$@\"\n", line.join(" "));
            let path = dir.join("sign-bridge");
            std::fs::write(&path, script).map_err(|e| format!("{}: {e}", path.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            Ok(path.to_string_lossy().into_owned())
        }
    }
}

/// Adds `git config` pairs to `vars` through `GIT_CONFIG_COUNT`, after the
/// ones `vars` already sets that way. Other pairs pass as variables.
pub(crate) fn add_git_config(vars: &mut Vec<(String, String)>, pairs: Vec<(String, String)>) {
    let start = (vars.iter().rev())
        .find(|(key, _)| key == "GIT_CONFIG_COUNT")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    vars.retain(|(key, _)| key != "GIT_CONFIG_COUNT");
    let mut count = start;
    for (key, value) in pairs {
        if key.contains('.') {
            vars.push((format!("GIT_CONFIG_KEY_{count}"), key));
            vars.push((format!("GIT_CONFIG_VALUE_{count}"), value));
            count += 1;
        } else {
            vars.push((key, value));
        }
    }
    vars.push(("GIT_CONFIG_COUNT".into(), count.to_string()));
}

/// Answers the connections of an agent socket.
#[cfg(unix)]
fn serve_agent(listener: &std::os::unix::net::UnixListener, hub: &Weak<Hub>, wait: Duration) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let Some(hub) = hub.upgrade() else {
            return;
        };
        std::thread::spawn(move || {
            while let Ok(Some(message)) = ssh_agent::read_message(&mut stream) {
                let answer = hub.agent_answer(&message, wait);
                if ssh_agent::write_message(&mut stream, &answer).is_err() {
                    break;
                }
            }
        });
    }
}

#[cfg(unix)]
impl Hub {
    /// The answer to the agent request `message`, see the module docs.
    /// `wait` is how long a signature in a namespace waits.
    fn agent_answer(&self, message: &[u8], wait: Duration) -> Vec<u8> {
        match ssh_agent::parse_request(message) {
            Request::Identities => {
                if self.agent_connected()
                    && let Some(answer) = self.agent(message, IDENTITIES_WAIT)
                {
                    if answer.first() == Some(&ssh_agent::IDENTITIES_ANSWER) {
                        *self.identities.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(answer.clone());
                    }
                    return answer;
                }
                (self.identities.lock().unwrap_or_else(|e| e.into_inner()))
                    .clone()
                    .unwrap_or_else(ssh_agent::no_identities)
            }
            Request::Sign { data, .. } => {
                let wait = match ssh_agent::purpose(data) {
                    Purpose::Signature { .. } => wait,
                    _ if self.agent_connected() => LOGIN_WAIT,
                    _ => return ssh_agent::failure(),
                };
                self.agent(message, wait).unwrap_or_else(ssh_agent::failure)
            }
            Request::Other => ssh_agent::failure(),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::proto::Msg;
    use crate::sandboxes::{AgentAnswer, Capabilities, Event, Hello};
    use std::sync::mpsc;

    #[test]
    fn forwards_read_and_write_their_variable() {
        assert_eq!(
            Forwards::parse("sign, agent"),
            Forwards {
                sign: true,
                agent: true
            }
        );
        assert_eq!(Forwards::parse("other"), Forwards::default());
        assert_eq!(Forwards::default().value(), None);
        let sign = Forwards {
            sign: true,
            agent: false,
        };
        assert_eq!(sign.value().as_deref(), Some("sign"));
    }

    #[test]
    fn git_config_pairs_go_after_the_ones_set_before() {
        let mut vars = vec![
            ("GIT_CONFIG_COUNT".to_owned(), "1".to_owned()),
            ("GIT_CONFIG_KEY_0".to_owned(), "a.b".to_owned()),
            ("GIT_CONFIG_VALUE_0".to_owned(), "c".to_owned()),
        ];
        add_git_config(
            &mut vars,
            vec![
                ("gpg.program".into(), "/b".into()),
                ("OTHER".into(), "x".into()),
            ],
        );
        let get = |key: &str| {
            vars.iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("GIT_CONFIG_COUNT"), Some("2"));
        assert_eq!(get("GIT_CONFIG_KEY_1"), Some("gpg.program"));
        assert_eq!(get("GIT_CONFIG_VALUE_1"), Some("/b"));
        assert_eq!(get("OTHER"), Some("x"));
        assert_eq!(
            vars.iter().filter(|(k, _)| k == "GIT_CONFIG_COUNT").count(),
            1
        );
    }

    #[test]
    fn a_bridge_with_a_flag_gets_a_script() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(bridge_program(dir.path(), &["/b".into()]).unwrap(), "/b");
        let script = bridge_program(dir.path(), &["/opt/it's".into(), "--flag".into()]).unwrap();
        let text = std::fs::read_to_string(script).unwrap();
        assert_eq!(text, "#!/bin/sh\nexec '/opt/it'\\''s' '--flag' \"$@\"\n");
    }

    #[test]
    fn host_terminals_get_a_signing_proxy_and_an_agent_that_ask_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = super::super::tests::sandboxes(dir.path());
        let spec = OpenSpec {
            vars: vec![(FORWARD_VAR.into(), "sign,agent".into())],
            ..OpenSpec::default()
        };
        let spec = sandboxes.forward("o", &spec);
        let get = |key: &str| {
            spec.vars
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get(FORWARD_VAR), None);
        assert_eq!(get("GIT_CONFIG_COUNT").as_deref(), Some("2"));
        assert_eq!(get("GIT_CONFIG_VALUE_0").as_deref(), Some("/bin/true"));
        let url = get(cmdterm_env::SIGN_PROXY_VAR).unwrap();
        assert!(url.starts_with("http://cmdterm:"), "{url}");
        let socket = PathBuf::from(get("SSH_AUTH_SOCK").unwrap());
        // The same key gets the same proxy and agent again.
        assert_eq!(
            sandboxes
                .forward(
                    "o",
                    &OpenSpec {
                        vars: vec![(FORWARD_VAR.into(), "sign".into())],
                        ..OpenSpec::default()
                    }
                )
                .vars
                .iter()
                .find(|(k, _)| k == cmdterm_env::SIGN_PROXY_VAR)
                .map(|(_, v)| v.clone()),
            Some(url)
        );

        // Without a client, the agent lists no keys and refuses logins.
        let mut agent = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        let mut ask = |message: &[u8]| {
            ssh_agent::write_message(&mut agent, message).unwrap();
            ssh_agent::read_message(&mut agent).unwrap().unwrap()
        };
        assert_eq!(
            ask(&[ssh_agent::REQUEST_IDENTITIES]),
            ssh_agent::no_identities()
        );
        assert_eq!(
            ask(&[ssh_agent::SIGN_REQUEST, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            ssh_agent::failure()
        );
        assert_eq!(ask(&[19]), ssh_agent::failure());

        // A client that answers gets the requests and its answers go back.
        let (tx, rx) = mpsc::sync_channel(16);
        let mut channel = sandboxes.events(7, "o", tx);
        let hello = Hello {
            hello: Capabilities {
                sign: true,
                agent: true,
            },
        };
        let mut line = serde_json::to_vec(&hello).unwrap();
        line.push(b'\n');
        channel.input(line);
        let answering = std::thread::spawn(move || {
            loop {
                let Msg::Data(_, line) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
                    continue;
                };
                if let Ok(Event::Agent { requests }) = serde_json::from_slice(&line)
                    && let Some(request) = requests.first()
                {
                    assert_eq!(request.message, [ssh_agent::REQUEST_IDENTITIES]);
                    let answer = AgentAnswer {
                        agent: request.id,
                        message: vec![ssh_agent::IDENTITIES_ANSWER, 0, 0, 0, 1],
                    };
                    let mut line = serde_json::to_vec(&answer).unwrap();
                    line.push(b'\n');
                    channel.input(line);
                    return channel;
                }
            }
        });
        let listed = ask(&[ssh_agent::REQUEST_IDENTITIES]);
        assert_eq!(listed, [ssh_agent::IDENTITIES_ANSWER, 0, 0, 0, 1]);
        drop(answering.join().unwrap());
        // The list stays for when no client is connected.
        assert_eq!(ask(&[ssh_agent::REQUEST_IDENTITIES]), listed);
        sandboxes.stop();
    }

    #[test]
    fn sandboxes_of_the_app_sign_on_the_client_and_never_here() {
        use std::io::{Read, Write};
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = super::super::tests::sandboxes(dir.path());
        let socket = sandboxes.sandbox_sign("o", "/srv/p").unwrap();
        assert_eq!(sandboxes.sandbox_sign("o", "/srv/p").unwrap(), socket);
        assert_ne!(sandboxes.sandbox_sign("o", "/srv/q").unwrap(), socket);
        let sign = || {
            let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
            let head = "SIGN openpgp HTTP/1.1\r\nSign-Action: sign\r\nSign-Key: K\r\n\
                        Sign-Status-Fd: 2\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(b".\0\0\0\0").unwrap();
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).unwrap();
            String::from_utf8_lossy(&answer).into_owned()
        };

        // A client that does not sign: refused, not signed here unasked.
        let (tx, old) = mpsc::sync_channel(64);
        let mut channel = sandboxes.events(7, "o", tx);
        let answer = sign();
        assert!(
            answer.contains("no connected device of yours signs"),
            "{answer}"
        );

        // One that does gets the job with the project.
        let hello = Hello {
            hello: Capabilities {
                sign: true,
                agent: false,
            },
        };
        channel.input(format!("{}\n", serde_json::to_string(&hello).unwrap()).into_bytes());
        let signing = std::thread::spawn(move || {
            loop {
                let Msg::Data(_, line) = old.recv_timeout(Duration::from_secs(5)).unwrap() else {
                    continue;
                };
                let Ok(Event::Signing { jobs }) = serde_json::from_slice(&line) else {
                    continue;
                };
                let Some(job) = jobs.first() else { continue };
                let signed = crate::sandboxes::Signed {
                    signed: job.id,
                    output: cmdterm_env::SignOutput {
                        stdout: b"BY THE CLIENT".to_vec(),
                        ..Default::default()
                    },
                };
                let line = format!("{}\n", serde_json::to_string(&signed).unwrap());
                channel.input(line.into_bytes());
                return (channel, job.project.clone());
            }
        });
        // The hello may still be on its way.
        let answer = sign();
        assert!(answer.contains("BY THE CLIENT"), "{answer}");
        assert_eq!(signing.join().unwrap().1.as_deref(), Some("/srv/p"));
        sandboxes.stop();
    }
}
