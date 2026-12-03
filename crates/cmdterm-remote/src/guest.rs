//! Signing and the SSH agent for terminals in a VM on a server, on the
//! guest agent's side.
//!
//! A VM's programs cannot reach the server's loopback or sockets, so the
//! server listens where Firecracker connects the guest's vsock connections
//! to the host: `<vsock socket>_<port>` next to the VM's vsock socket, for
//! [`SIGN_PORT`] and [`AGENT_PORT`] (`sandboxes/forward.rs`). It asks the
//! guest for them with [`FORWARD_VAR`] among the variables of an open, and
//! passes the URL of the key's signing proxy on the server in
//! [`cmdterm_env::SIGN_PROXY_VAR`]. [`GuestBackend`] then starts, once per
//! guest agent, a loopback port and an agent socket that carry each
//! connection to the host, and gives the command:
//!
//! - for `sign`, `gpg.program` and `gpg.ssh.program` set to this
//!   executable as the proxy bridge, and the proxy's URL with the loopback
//!   port in place of the server's;
//! - for `agent`, `SSH_AUTH_SOCK` naming the agent socket.
//!
//! Guest agents from before pass the variables on and change nothing else.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::exec::{self, Channel, Outbox};
use crate::mux::Backend;
use crate::proto::OpenSpec;
use crate::sandboxes::Forwards;

/// The variable through which the server asks the guest for signing and
/// the SSH agent: `sign`, `agent` or both, like
/// [`crate::sandboxes::FORWARD_VAR`].
pub use crate::sandboxes::GUEST_FORWARD_VAR as FORWARD_VAR;
/// The host's vsock port for the signing proxy.
pub const SIGN_PORT: u32 = 7724;
/// The host's vsock port for the SSH agent.
pub const AGENT_PORT: u32 = 7725;

/// How the guest agent reaches the host.
#[derive(Clone, Debug)]
pub enum Host {
    /// Firecracker's vsock device, the host's context id 2.
    Vsock,
    /// A Unix socket per port, `<path>_<port>`, as Firecracker's host side
    /// names them, for a guest agent run with `--unix <path>` in tests.
    Unix(PathBuf),
}

impl Host {
    /// A stream to `port` on the host.
    pub fn connect(&self, port: u32) -> io::Result<UnixStream> {
        match self {
            Self::Unix(path) => UnixStream::connect(port_path(path, port)),
            Self::Vsock => vsock_connect(port),
        }
    }
}

/// Where Firecracker connects a guest's vsock connections to `port`.
pub fn port_path(socket: &Path, port: u32) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(format!("_{port}"));
    PathBuf::from(path)
}

#[cfg(target_os = "linux")]
fn vsock_connect(port: u32) -> io::Result<UnixStream> {
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, VsockAddr, connect, socket};
    use std::os::fd::AsRawFd;
    const VMADDR_CID_HOST: u32 = 2;
    let socket = socket(
        AddressFamily::Vsock,
        SockType::Stream,
        SockFlag::SOCK_CLOEXEC,
        None,
    )?;
    connect(socket.as_raw_fd(), &VsockAddr::new(VMADDR_CID_HOST, port))?;
    // Reads, writes and shutdowns are the same calls on any stream socket.
    Ok(UnixStream::from(socket))
}

#[cfg(not(target_os = "linux"))]
fn vsock_connect(_port: u32) -> io::Result<UnixStream> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "vsock exists only in Linux VMs",
    ))
}

/// The guest agent's channels: commands in the VM, with the forwards the
/// server asks for (see the module docs).
pub struct GuestBackend {
    host: Host,
    started: Mutex<Started>,
}

/// The forwards started so far.
#[derive(Default)]
struct Started {
    dir: Option<PathBuf>,
    /// The loopback port and the program git runs as `gpg`.
    sign: Option<(u16, String)>,
    agent: Option<PathBuf>,
}

impl GuestBackend {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            started: Mutex::default(),
        }
    }

    /// `spec` with the variables of the forwards it asks for in place of
    /// [`FORWARD_VAR`]. A forward that cannot start is left out, with a
    /// note on stderr.
    pub fn forward(&self, spec: &OpenSpec) -> OpenSpec {
        let mut spec = spec.clone();
        let Some(value) = (spec.vars.iter().rev())
            .find(|(key, _)| key == FORWARD_VAR)
            .map(|(_, value)| value.clone())
        else {
            return spec;
        };
        spec.vars.retain(|(key, _)| key != FORWARD_VAR);
        let wanted = Forwards::parse(&value);
        let url = (spec.vars.iter().rev())
            .find(|(key, _)| key == cmdterm_env::SIGN_PROXY_VAR)
            .map(|(_, value)| value.clone());
        spec.vars
            .retain(|(key, _)| key != cmdterm_env::SIGN_PROXY_VAR);
        if wanted.sign
            && let Some(url) = url
        {
            match self.sign() {
                Ok((port, program)) => crate::sandboxes::add_git_config(
                    &mut spec.vars,
                    vec![
                        ("gpg.program".into(), program.clone()),
                        ("gpg.ssh.program".into(), program),
                        (cmdterm_env::SIGN_PROXY_VAR.into(), local_url(&url, port)),
                    ],
                ),
                Err(error) => eprintln!("scriptschnell-term-remote guest: signing: {error}"),
            }
        }
        if wanted.agent {
            match self.agent() {
                Ok(path) => spec
                    .vars
                    .push(("SSH_AUTH_SOCK".into(), path.to_string_lossy().into_owned())),
                Err(error) => eprintln!("scriptschnell-term-remote guest: SSH agent: {error}"),
            }
        }
        spec
    }

    /// This agent's private directory for the bridge script and the agent
    /// socket.
    fn dir(started: &mut Started) -> io::Result<PathBuf> {
        if let Some(dir) = &started.dir {
            return Ok(dir.clone());
        }
        let dir = std::env::temp_dir().join(format!("cmdterm-guest-{}", std::process::id()));
        crate::create_private_dir(&dir)?;
        started.dir = Some(dir.clone());
        Ok(dir)
    }

    /// The loopback port that reaches the signing proxy, and the bridge.
    fn sign(&self) -> io::Result<(u16, String)> {
        let mut started = self.started.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sign) = &started.sign {
            return Ok(sign.clone());
        }
        let dir = Self::dir(&mut started)?;
        let program =
            crate::sandboxes::bridge_program(&dir, &bridge_command()?).map_err(io::Error::other)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let host = self.host.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Ok(upstream) = host.connect(SIGN_PORT) {
                    splice(stream, upstream);
                }
            }
        });
        started.sign = Some((port, program.clone()));
        Ok((port, program))
    }

    /// The socket that reaches the SSH agent.
    fn agent(&self) -> io::Result<PathBuf> {
        let mut started = self.started.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(path) = &started.agent {
            return Ok(path.clone());
        }
        let path = Self::dir(&mut started)?.join("agent.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        crate::sys::set_mode(&path, 0o600)?;
        let host = self.host.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Ok(upstream) = host.connect(AGENT_PORT) {
                    splice(stream, upstream);
                }
            }
        });
        started.agent = Some(path.clone());
        Ok(path)
    }
}

impl Backend for GuestBackend {
    fn open(&self, id: u32, spec: &OpenSpec, out: Outbox) -> Result<Box<dyn Channel>, String> {
        if !spec.vm.is_empty() {
            return Err(format!("this machine has no VM named {}", spec.vm));
        }
        exec::open_local(id, &self.forward(spec), out)
    }
}

/// The server's proxy `url` with `port` in place of its port. Both are
/// on loopback.
fn local_url(url: &str, port: u16) -> String {
    let base = url.rsplit_once(':').map_or(url, |(base, _)| base);
    format!("{base}:{port}")
}

/// The command line that runs this executable as the proxy bridge. The
/// guest agent of a built image runs through the dynamic loader it brings
/// (`image.rs`), which is then what `current_exe` names, so the bridge
/// runs the same way.
fn bridge_command() -> io::Result<Vec<String>> {
    let exe = std::env::current_exe()?;
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other(format!("{} is not UTF-8", path.display())))
    };
    let loader = exe
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("ld-"));
    let program = std::env::args_os().next().map(PathBuf::from);
    let mut words = match (loader, program) {
        (true, Some(program)) if program.is_absolute() && program != exe => vec![
            text(&exe)?,
            "--library-path".to_owned(),
            text(exe.parent().unwrap_or(Path::new("/")))?,
            text(&program)?,
        ],
        _ => vec![text(&exe)?],
    };
    words.push(cmdterm_env::BUILT_IN_BRIDGE_FLAG.to_owned());
    Ok(words)
}

/// A stream whose two directions can be used from two threads.
pub(crate) trait Duplex: Read + Write + Send + Sized + 'static {
    fn split(&self) -> io::Result<Self>;
    fn close_write(&self);
}

impl Duplex for UnixStream {
    fn split(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

impl Duplex for TcpStream {
    fn split(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn close_write(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

/// Copies between `a` and `b` both ways until each side ends its
/// writing.
pub(crate) fn splice(a: impl Duplex, b: impl Duplex) {
    let (Ok(a_back), Ok(b_back)) = (a.split(), b.split()) else {
        return;
    };
    std::thread::spawn(move || {
        let (mut a, mut b) = (a, b);
        let _ = io::copy(&mut a, &mut b);
        b.close_write();
    });
    std::thread::spawn(move || {
        let (mut a, mut b) = (a_back, b_back);
        let _ = io::copy(&mut b, &mut a);
        a.close_write();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proxy_url_points_at_the_local_port() {
        assert_eq!(
            local_url("http://cmdterm:secret@127.0.0.1:4100", 9),
            "http://cmdterm:secret@127.0.0.1:9"
        );
    }

    #[test]
    fn a_vm_terminal_gets_the_bridge_the_proxy_and_an_agent_on_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("vsock.sock");
        // The host's ends: answer each connection with its port.
        for port in [SIGN_PORT, AGENT_PORT] {
            let listener = UnixListener::bind(port_path(&socket, port)).unwrap();
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let mut line = String::new();
                    let _ = stream.read_to_string(&mut line);
                    let _ = write!(stream, "{port}:{line}");
                }
            });
        }
        let backend = GuestBackend::new(Host::Unix(socket));
        let spec = OpenSpec {
            vars: vec![
                (FORWARD_VAR.into(), "sign,agent".into()),
                (
                    cmdterm_env::SIGN_PROXY_VAR.into(),
                    "http://cmdterm:t@127.0.0.1:1".into(),
                ),
            ],
            ..OpenSpec::default()
        };
        let spec = backend.forward(&spec);
        let get = |key: &str| {
            (spec.vars.iter().rev())
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get(FORWARD_VAR), None);
        assert_eq!(get("GIT_CONFIG_KEY_0").as_deref(), Some("gpg.program"));
        assert_eq!(get("GIT_CONFIG_COUNT").as_deref(), Some("2"));
        let url = get(cmdterm_env::SIGN_PROXY_VAR).unwrap();
        let port: u16 = url.rsplit_once(':').unwrap().1.parse().unwrap();
        assert!(url.starts_with("http://cmdterm:t@127.0.0.1:"), "{url}");
        assert_ne!(port, 1);
        assert_eq!(
            ask(TcpStream::connect(("127.0.0.1", port)).unwrap()),
            format!("{SIGN_PORT}:hi")
        );
        let agent = get("SSH_AUTH_SOCK").unwrap();
        assert_eq!(
            ask(UnixStream::connect(agent).unwrap()),
            format!("{AGENT_PORT}:hi")
        );
    }

    /// Writes `hi` to `stream`, ends its writing and reads the answer.
    fn ask(mut stream: impl Duplex) -> String {
        stream.write_all(b"hi").unwrap();
        stream.close_write();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }
}
