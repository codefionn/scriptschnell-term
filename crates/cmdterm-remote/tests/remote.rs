//! End-to-end tests: a server in this process, the real `scriptschnell-term-remote`
//! binary as client, and a stand-in for Firecracker that runs the guest
//! agent on the VM's vsock socket path. Unix only, like the agent.

#![cfg(unix)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use cmdterm_remote::Paths;
use cmdterm_remote::keys::{self, Identity};
use cmdterm_remote::server::{Server, ServerConfig};
use cmdterm_remote::vm::FirecrackerConfig;

const BIN: &str = env!("CARGO_BIN_EXE_scriptschnell-term-remote");

struct Setup {
    server: std::sync::Arc<Server>,
    _dir: tempfile::TempDir,
    root: PathBuf,
    client: Paths,
    address: String,
}

/// A server with `config`, and a client that trusts it. The client key is
/// authorized with `options` as its `authorized_keys` prefix.
fn setup(config: ServerConfig, options: &str) -> Setup {
    // The bridge is set once per process, and every server's first command
    // fixes it (`scope_exe`), so it goes in before any server runs. A test
    // binary has none of its own.
    cmdterm_env::set_proxy_bridge(PathBuf::from("/usr/bin/true"));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let server_paths = Paths::new(Some(root.join("server")));
    let client = Paths::new(Some(root.join("client")));
    let client_id = Identity::load_or_generate(&client.identity()).unwrap();
    keys::authorize(
        &server_paths.authorized_keys(),
        &format!("{options} {}", client_id.public().to_line("test")),
    )
    .unwrap();
    let identity = Identity::load_or_generate(&server_paths.identity()).unwrap();
    let server = Server::with_config(server_paths, identity, config);
    let address = server.spawn("127.0.0.1:0").unwrap().to_string();
    keys::trust_host(&client.known_hosts(), &address, server.public_key()).unwrap();
    Setup {
        server,
        _dir: dir,
        root,
        client,
        address,
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.server.shutdown();
    }
}

impl Setup {
    fn exec(&self, extra: &[&str], command: &[&str]) -> Output {
        Command::new(BIN)
            .arg("--config-dir")
            .arg(&self.client.config_dir)
            .args(["exec", "--target", &self.address])
            .args(extra)
            .arg("--")
            .args(command)
            .env("CMDTERM_REMOTE_PERSIST_SECS", "3")
            .output()
            .unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `a,b` reaches the server b through the server a, which only carries
/// the bytes: b checks the client's own key, and the client b's.
#[test]
fn a_server_reaches_another_through_it() {
    let gate = setup(ServerConfig::default(), "");
    let inner_dir = tempfile::tempdir().unwrap();
    let inner_paths = Paths::new(Some(inner_dir.path().join("server")));
    let client_id = Identity::load(&gate.client.identity()).unwrap();
    keys::authorize(
        &inner_paths.authorized_keys(),
        &client_id.public().to_line("test"),
    )
    .unwrap();
    let inner_identity = Identity::load_or_generate(&inner_paths.identity()).unwrap();
    let inner = Server::with_config(inner_paths, inner_identity, ServerConfig::default());
    let inner_address = inner.spawn("127.0.0.1:0").unwrap().to_string();
    let chain = format!("{},{inner_address}", gate.address);
    let exec = |extra: &[&str]| {
        Command::new(BIN)
            .arg("--config-dir")
            .arg(&gate.client.config_dir)
            .args(["exec", "--target", &chain])
            .args(extra)
            .args(["--", "sh", "-c", "printf inner; exit 3"])
            .env("CMDTERM_REMOTE_PERSIST_SECS", "3")
            .output()
            .unwrap()
    };

    // The inner server's key is not trusted yet.
    let out = exec(&["--direct"]);
    assert_ne!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("not trusted"),
        "{}",
        text(&out.stderr)
    );

    let trust = Command::new(BIN)
        .arg("--config-dir")
        .arg(&gate.client.config_dir)
        .args([
            "trust",
            &chain,
            "--fingerprint",
            &inner.public_key().fingerprint(),
        ])
        .output()
        .unwrap();
    assert!(trust.status.success(), "{}", text(&trust.stderr));
    for extra in [&["--direct"][..], &[]] {
        let out = exec(extra);
        assert_eq!(text(&out.stdout), "inner", "{}", text(&out.stderr));
        assert_eq!(out.status.code(), Some(3));
    }
    inner.shutdown();
}

/// `allow_jump: false` keeps a server from connecting onwards.
#[test]
fn a_server_can_refuse_to_connect_onwards() {
    let config: ServerConfig = serde_json::from_str(r#"{"allow_jump": false}"#).unwrap();
    let s = setup(config, "");
    let out = s.exec(&["--direct"], &["cmdterm-remote:connect", "127.0.0.1:1"]);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        text(&out.stderr).contains("allow_jump"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn direct_exec_carries_output_stderr_cwd_env_and_exit_code() {
    let s = setup(ServerConfig::default(), "");
    let out = s.exec(
        &["--direct", "--cwd", "/tmp", "--env", "GREETING=hi"],
        &[
            "sh",
            "-c",
            "printf \"$GREETING from $(pwd)\"; printf oops >&2; exit 7",
        ],
    );
    assert_eq!(text(&out.stdout), "hi from /tmp");
    assert_eq!(text(&out.stderr), "oops");
    assert_eq!(out.status.code(), Some(7));
}

/// A terminal on the host that asks for signing and the SSH agent on the
/// client gets git's signing programs, the signing proxy and an agent
/// socket in place of the request.
#[test]
fn host_commands_get_signing_and_the_agent_they_ask_for() {
    let s = setup(ServerConfig::default(), "");
    let out = s.exec(
        &["--direct", "--env", "CMDTERM_REMOTE_FORWARD=sign,agent"],
        &[
            "sh",
            "-c",
            "printf '%s|%s|%s|%s|' \"$CMDTERM_REMOTE_FORWARD\" \"$GIT_CONFIG_KEY_0\" \
             \"$GIT_CONFIG_COUNT\" \"${CMDTERM_SIGN_PROXY%%:*}\"; test -S \"$SSH_AUTH_SOCK\" && echo socket",
        ],
    );
    assert_eq!(
        text(&out.stdout),
        "|gpg.program|2|http|socket\n",
        "{}",
        text(&out.stderr)
    );
}

/// `--forward` carries connections to a socket on the server back to one
/// on the client, while the command runs.
#[test]
fn forwards_reach_the_client_socket_while_the_command_runs() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let s = setup(ServerConfig::default(), "");
    let local = s.root.join("local.sock");
    let inside = s.root.join("inside.sock");
    let listener = UnixListener::bind(&local).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 4];
            stream.read_exact(&mut request).unwrap();
            stream.write_all(b"pong:").unwrap();
            stream.write_all(&request).unwrap();
        }
    });
    let forward = format!("{}={}", inside.display(), local.display());
    let mut child = Command::new(BIN)
        .arg("--config-dir")
        .arg(&s.client.config_dir)
        .args(["exec", "--target", &s.address, "--forward", &forward])
        .args(["--", "sleep", "3"])
        .env("CMDTERM_REMOTE_PERSIST_SECS", "3")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !inside.exists() {
        assert!(Instant::now() < deadline, "the forward never listened");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut stream = UnixStream::connect(&inside).unwrap();
    stream.write_all(b"ping").unwrap();
    let mut reply = [0u8; 9];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"pong:ping");
    assert!(child.wait().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(10);
    while inside.exists() {
        assert!(
            Instant::now() < deadline,
            "the forward outlived its command"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn exec_shares_a_master_connection() {
    let s = setup(ServerConfig::default(), "");
    let socket = cmdterm_remote::client::master_socket(&s.client, &s.address);
    let first = s.exec(&[], &["echo", "one"]);
    assert_eq!(text(&first.stdout), "one\n", "{}", text(&first.stderr));
    assert!(socket.exists(), "master socket at {}", socket.display());
    let second = s.exec(&[], &["sh", "-c", "cat; exit 3"]);
    assert_eq!(second.status.code(), Some(3));
    // Many short commands at once, like a VCS poll.
    let runs: Vec<_> = (0..8)
        .map(|i| {
            Command::new(BIN)
                .arg("--config-dir")
                .arg(&s.client.config_dir)
                .args(["exec", "--target", &s.address, "--", "echo"])
                .arg(i.to_string())
                .output()
        })
        .collect();
    for (i, run) in runs.into_iter().enumerate() {
        assert_eq!(text(&run.unwrap().stdout), format!("{i}\n"));
    }
    // The master leaves once idle.
    let deadline = Instant::now() + Duration::from_secs(15);
    while socket.exists() {
        assert!(Instant::now() < deadline, "master did not exit when idle");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The app starts several commands at once when it first reaches a machine.
/// Each finds no master and starts one; all but one of those give way.
#[test]
fn commands_started_together_share_the_first_master() {
    let setup = setup(ServerConfig::default(), "");
    let started = Instant::now();
    let children: Vec<_> = (0..6)
        .map(|_| {
            Command::new(BIN)
                .arg("--config-dir")
                .arg(&setup.client.config_dir)
                .args(["exec", "--target", &setup.address, "--", "echo", "hi"])
                .env("CMDTERM_REMOTE_PERSIST_SECS", "20")
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert_eq!(text(&out.stdout), "hi\n");
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// Out of reach of the server, the masters of many terminals do not try one
/// after the other: those that waited take the answer of the one that tried.
#[test]
fn masters_that_waited_share_the_failure() {
    let setup = setup(ServerConfig::default(), "");
    // Takes connections and never answers the handshake.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap().to_string();
    let started = Instant::now();
    let children: Vec<_> = (0..4)
        .map(|_| {
            Command::new(BIN)
                .arg("--config-dir")
                .arg(&setup.client.config_dir)
                .args(["exec", "--target", &address, "--", "true"])
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(255), "{}", text(&out.stderr));
    }
    // One handshake times out after 10 seconds.
    assert!(
        started.elapsed() < Duration::from_secs(18),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn untrusted_and_unauthorized_logins_fail_with_guidance() {
    let s = setup(ServerConfig::default(), "");
    std::fs::remove_file(s.client.known_hosts()).unwrap();
    let out = s.exec(&["--direct"], &["true"]);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        text(&out.stderr).contains("scriptschnell-term-remote trust"),
        "{}",
        text(&out.stderr)
    );

    let other = Paths::new(Some(s.root.join("stranger")));
    let stranger = Identity::load_or_generate(&other.identity()).unwrap();
    drop(stranger);
    let fp = cmdterm_remote::client::trust(&other, &s.address, |_, _| true).unwrap();
    assert!(matches!(fp, cmdterm_remote::client::TrustOutcome::Added));
    let out = Command::new(BIN)
        .arg("--config-dir")
        .arg(&other.config_dir)
        .args(["exec", "--direct", "--target", &s.address, "--", "true"])
        .output()
        .unwrap();
    assert!(
        text(&out.stderr).contains("key not authorized"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn environment_remote_runs_commands_and_ptys() {
    let s = setup(ServerConfig::default(), "");
    cmdterm_env::set_remote_client(cmdterm_env::RemoteClient {
        program: BIN.into(),
        config_dir: Some(s.client.config_dir.clone()),
    });
    let env = cmdterm_env::Environment::Remote(cmdterm_env::RemoteTarget::new(&s.address));
    let out = env
        .command("sh")
        .args(["-c", "printf \"%s\" \"$1\"", "sh", "it's quoted"])
        .stdout()
        .unwrap();
    assert_eq!(text(&out), "it's quoted");

    let pty = cmdterm_env::pty::Pty::open(cmdterm_env::pty::PtySize {
        rows: 12,
        cols: 50,
        pixel_width: 0,
        pixel_height: 0,
    })
    .unwrap();
    let mut child = pty
        .spawn(
            &env.command("sh")
                .args(["-c", "stty size; tty >/dev/null && echo has-tty"])
                .to_pty(),
        )
        .unwrap();
    let mut reader = pty.reader().unwrap();
    let status = child.wait().unwrap();
    let mut output = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(5);
    while !text(&output).contains("has-tty") && Instant::now() < deadline {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => output.extend_from_slice(&buf[..n]),
        }
    }
    assert!(status.success());
    assert!(text(&output).contains("12 50"), "{}", text(&output));
    assert!(text(&output).contains("has-tty"), "{}", text(&output));
}

/// A background command can write to both streams. They keep separate
/// compression histories, even when their writes interleave.
#[test]
fn remote_commands_compress_stdout_and_stderr_separately() {
    let s = setup(ServerConfig::default(), "");
    let stdout = b"\x1b[32m\0file name\xff\x1b[0m\n".repeat(8192);
    let stderr = b"\x1b[31mwarning: file skipped\x1b[0m\n".repeat(8192);
    let out = s.root.join("out");
    let err = s.root.join("err");
    std::fs::write(&out, &stdout).unwrap();
    std::fs::write(&err, &stderr).unwrap();
    for options in [&[][..], &["--direct"]] {
        let result = s.exec(
            options,
            &[
                "sh",
                "-c",
                "cat \"$1\" & cat \"$2\" >&2; wait; exit 7",
                "sh",
                out.to_str().unwrap(),
                err.to_str().unwrap(),
            ],
        );
        assert_eq!(result.status.code(), Some(7));
        assert!(result.stdout == stdout);
        assert!(result.stderr == stderr);
    }
}

/// Both the master and a direct connection carry binary output without
/// changing it, for ordinary PTYs and for sessions.
#[test]
fn pty_output_round_trips_through_the_master_and_directly() {
    let s = setup(ServerConfig::default(), "");
    let bytes = b"\x1b[32m\0remote terminal\xff\x1b[0m\r".repeat(8192);
    let file = s.root.join("output");
    std::fs::write(&file, &bytes).unwrap();
    for options in [
        &["--pty"][..],
        &["--pty", "--direct"],
        &["--pty", "--session", "master"],
        &["--pty", "--direct", "--session", "direct"],
    ] {
        let result = s.exec(options, &["cat", file.to_str().unwrap()]);
        assert!(result.status.success(), "{}", text(&result.stderr));
        assert_eq!(result.stdout.len(), bytes.len(), "{options:?}");
        assert!(result.stdout == bytes, "{options:?}");
    }
}

/// A TCP forwarder in front of the server whose connections the test can
/// cut, like a network that goes away.
struct Cuttable {
    address: String,
    streams: std::sync::Arc<std::sync::Mutex<Vec<std::net::TcpStream>>>,
}

impl Cuttable {
    fn new(upstream: &str) -> Self {
        use std::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let streams = std::sync::Arc::<std::sync::Mutex<Vec<TcpStream>>>::default();
        let (upstream, kept) = (upstream.to_owned(), streams.clone());
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let client = client.unwrap();
                let server = TcpStream::connect(&upstream).unwrap();
                let mut list = kept.lock().unwrap();
                list.push(client.try_clone().unwrap());
                list.push(server.try_clone().unwrap());
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(std::net::Shutdown::Both);
                    });
                }
            }
        });
        Self { address, streams }
    }

    fn cut(&self) {
        for stream in self.streams.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Standard output of a child, collected by a thread.
struct Collected(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Collected {
    fn new(mut source: impl Read + Send + 'static) -> Self {
        let bytes = std::sync::Arc::<std::sync::Mutex<Vec<u8>>>::default();
        let sink = bytes.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = source.read(&mut buf) {
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Self(bytes)
    }

    fn text(&self) -> String {
        text(&self.0.lock().unwrap())
    }

    fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.text().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "no {needle:?} in {:?}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Kills the child when a test fails, since a session's client would
/// reconnect forever.
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A session survives a cut connection and its client: the client
/// reconnects without showing output twice and sends what was typed
/// meanwhile, a new client gets the buffered output, and `--end` stops it.
#[test]
fn sessions_survive_lost_connections_and_clients() {
    use std::io::Write;
    use std::process::Stdio;
    let s = setup(ServerConfig::default(), "");
    let net = Cuttable::new(&s.address);
    keys::trust_host(&s.client.known_hosts(), &net.address, s.server.public_key()).unwrap();
    let session = |extra: &[&str]| {
        let mut command = Command::new(BIN);
        command
            .arg("--config-dir")
            .arg(&s.client.config_dir)
            .args(["exec", "--direct", "--target", &net.address])
            .args(["--pty", "--session", "e2e"])
            .args(extra);
        command
    };
    let script =
        "stty -echo; read a; printf '%08000d' 1; echo got-$a; read b; echo got-$b; sleep 30";
    let mut first = Reaped(
        session(&["--", "sh", "-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = first.0.stdin.take().unwrap();
    let out = Collected::new(first.0.stdout.take().unwrap());
    let err = Collected::new(first.0.stderr.take().unwrap());
    stdin.write_all(b"one\n").unwrap();
    out.wait_for("got-one");

    net.cut();
    err.wait_for("reconnecting");
    stdin.write_all(b"two\n").unwrap();
    out.wait_for("got-two");
    assert_eq!(out.text().matches("got-one").count(), 1, "{}", out.text());

    // Lost again, it says so again.
    net.cut();
    let deadline = Instant::now() + Duration::from_secs(20);
    while err.text().matches("reconnecting").count() < 2 {
        assert!(Instant::now() < deadline, "{}", err.text());
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(first);

    let mut second = Reaped(
        session(&["--", "sh", "-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let replay = Collected::new(second.0.stdout.take().unwrap());
    replay.wait_for("got-two");
    assert!(replay.text().contains("got-one"), "{}", replay.text());

    let end = session(&["--end"]).output().unwrap();
    assert_eq!(end.status.code(), Some(0), "{}", text(&end.stderr));
    let status = second.0.wait().unwrap();
    assert_eq!(status.code(), Some(128 + 9));
    let again = session(&["--end"]).output().unwrap();
    assert_eq!(again.status.code(), Some(1));
}

/// A server that stops does not look like a program that exited: the client
/// waits for it, and exits with a code of its own once the server is back
/// without the session. `--attach` never starts a program either.
#[test]
fn a_session_its_server_no_longer_has_is_told_from_one_that_ended() {
    use cmdterm_remote::session::GONE_EXIT;
    use std::process::Stdio;
    let mut s = setup(ServerConfig::default(), "");
    let session = |name: &str, extra: &[&str]| {
        let mut command = Command::new(BIN);
        command
            .arg("--config-dir")
            .arg(&s.client.config_dir)
            .args(["exec", "--direct", "--target", &s.address])
            .args(["--pty", "--session", name])
            .args(extra);
        command
    };
    let ran = s.root.join("ran");
    let touch = format!("touch '{}'", ran.display());
    let none = session("none", &["--attach", "--", "sh", "-c", &touch])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(none.status.code(), Some(GONE_EXIT));
    assert!(text(&none.stderr).contains("no longer runs"));
    assert!(!ran.exists());

    let first = Reaped(
        session("kept", &["--", "sh", "-c", "echo up; sleep 30"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut first = first;
    Collected::new(first.0.stdout.take().unwrap()).wait_for("up");
    drop(first);
    let mut second = Reaped(
        session("kept", &["--attach", "--", "sh", "-c", &touch])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    Collected::new(second.0.stdout.take().unwrap()).wait_for("up");
    let err = Collected::new(second.0.stderr.take().unwrap());

    s.server.stop();
    err.wait_for("reconnecting");
    assert!(second.0.try_wait().unwrap().is_none());
    let next = Server::new(Paths::new(Some(s.root.join("server")))).unwrap();
    next.spawn(&s.address).unwrap();
    s.server = next;
    assert_eq!(second.0.wait().unwrap().code(), Some(GONE_EXIT));
    assert!(!ran.exists());
}

/// A session's forwarded socket stays the same file across a lost
/// connection, since a sandbox has that one bound, and reaches the client's
/// socket again. A server that takes over for a changed `server.json` goes
/// on with both.
#[test]
fn a_sessions_forward_and_program_go_on_when_the_connection_or_server_changes() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::Stdio;
    let mut s = setup(ServerConfig::default(), "");
    let net = Cuttable::new(&s.address);
    keys::trust_host(&s.client.known_hosts(), &net.address, s.server.public_key()).unwrap();
    let (local, inside) = (s.root.join("local.sock"), s.root.join("inside.sock"));
    let listener = UnixListener::bind(&local).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = stream.unwrap().write_all(b"hello");
        }
    });
    let mut client = Reaped(
        Command::new(BIN)
            .arg("--config-dir")
            .arg(&s.client.config_dir)
            .args(["exec", "--direct", "--target", &net.address])
            .args(["--pty", "--session", "fwd", "--forward"])
            .arg(format!("{}={}", inside.display(), local.display()))
            .args(["--", "sh", "-c"])
            .arg("stty -echo; while read l; do echo got-$l; done")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = client.0.stdin.take().unwrap();
    let out = Collected::new(client.0.stdout.take().unwrap());
    let err = Collected::new(client.0.stderr.take().unwrap());
    let answers = || {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut reply = String::new();
            let mut stream = UnixStream::connect(&inside).unwrap();
            // Ends at once while no client is there.
            let _ = stream.read_to_string(&mut reply);
            if reply == "hello" {
                return;
            }
            assert!(Instant::now() < deadline, "the forward stayed dead");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    stdin.write_all(b"one\n").unwrap();
    out.wait_for("got-one");
    answers();
    let inode = std::fs::metadata(&inside).unwrap().ino();

    net.cut();
    err.wait_for("reconnecting");
    answers();
    stdin.write_all(b"two\n").unwrap();
    out.wait_for("got-two");

    let paths = Paths::new(Some(s.root.join("server")));
    ServerConfig::edit(&paths, |map| {
        map.insert("share_projects".into(), false.into());
    })
    .unwrap();
    let next = Server::succeeding(&s.server).unwrap();
    s.server.hand_over(&next);
    next.spawn(&s.address).unwrap();
    s.server = next;
    answers();
    stdin.write_all(b"three\n").unwrap();
    out.wait_for("got-three");
    assert_eq!(out.text().matches("got-one").count(), 1, "{}", out.text());
    assert_eq!(std::fs::metadata(&inside).unwrap().ino(), inode);

    // One that no longer offers the host ends what runs there.
    ServerConfig::edit(&paths, |map| {
        map.insert("offer_host".into(), false.into());
    })
    .unwrap();
    let next = Server::succeeding(&s.server).unwrap();
    s.server.hand_over(&next);
    s.server = next;
    assert!(!inside.exists());
}

/// A key that may no longer use the host cannot attach to the host session
/// it started before, but can still end it.
#[test]
fn a_key_made_vm_only_cannot_attach_to_its_host_session() {
    use std::process::Stdio;
    let s = setup(ServerConfig::default(), "");
    let session = |extra: &[&str]| {
        let mut command = Command::new(BIN);
        command
            .arg("--config-dir")
            .arg(&s.client.config_dir)
            .args(["exec", "--direct", "--target", &s.address])
            .args(["--pty", "--session", "kept"])
            .args(extra);
        command
    };
    let mut first = Reaped(
        session(&["--", "sh", "-c", "echo started; sleep 30"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let out = Collected::new(first.0.stdout.take().unwrap());
    out.wait_for("started");
    drop(first);

    let authorized = Paths::new(Some(s.root.join("server"))).authorized_keys();
    let line = std::fs::read_to_string(&authorized).unwrap();
    std::fs::write(&authorized, format!("vm-only {}\n", line.trim())).unwrap();
    let again = session(&["--", "sh", "-c", "echo again"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(255));
    assert!(
        text(&again.stderr).contains("may only use VMs"),
        "{}",
        text(&again.stderr)
    );
    assert!(!text(&again.stdout).contains("started"));
    let end = session(&["--end"]).output().unwrap();
    assert_eq!(end.status.code(), Some(0), "{}", text(&end.stderr));
}

/// The connection of a session's first open dropped before `Attached`
/// reached the client, and the program exited meanwhile. The client's
/// next open, flagged `exit_if_ended`, gets the exit, and the program does
/// not run a second time. A new run under the same name is not ended by
/// that exit.
#[test]
fn an_open_whose_attach_was_lost_does_not_run_an_ended_program_again() {
    use cmdterm_remote::proto::{Msg, OpenSpec};
    use cmdterm_remote::session::{LIST_PROGRAM, SessionInfo};
    use cmdterm_remote::transport::{FrameRead, FrameWrite};
    let s = setup(ServerConfig::default(), "");
    let runs = s.root.join("runs");
    let spec = OpenSpec {
        pty: Some((80, 24)),
        program: "sh".into(),
        args: vec![
            "-c".into(),
            format!("echo run >> '{}'; exit 5", runs.display()),
        ],
        session: "lost-attach".into(),
        run: Some(1),
        ..OpenSpec::default()
    };
    // Sends `msg` on a new connection and returns what the server answers
    // until the channel ends.
    let open = |msg: Msg| {
        let mut conn = cmdterm_remote::client::connect(&s.client, &s.address).unwrap();
        let mut buf = Vec::new();
        msg.encode(&mut buf);
        conn.writer.write_frame(&buf).unwrap();
        let mut answers = Vec::new();
        while conn.reader.read_frame(&mut buf).unwrap() {
            let answer = Msg::decode(&buf).unwrap();
            let done = matches!(answer, Msg::Exit(..) | Msg::OpenFailed(..));
            answers.push(answer);
            if done {
                break;
            }
        }
        answers
    };

    // The exit is queued for this connection, which then drops: the
    // client of the real network saw neither it nor `Attached`.
    let first = open(Msg::Open(1, spec.clone()));
    assert!(matches!(first.last(), Some(Msg::Exit(1, 5))), "{first:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = open(Msg::Open(
            2,
            OpenSpec {
                program: LIST_PROGRAM.into(),
                ..OpenSpec::default()
            },
        ));
        let Some(Msg::Data(_, json)) = list.first() else {
            panic!("no list: {list:?}");
        };
        let sessions: Vec<SessionInfo> = serde_json::from_slice(json).unwrap();
        if sessions.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the session stayed: {sessions:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let again = open(Msg::Open(
        3,
        OpenSpec {
            exit_if_ended: true,
            ..spec.clone()
        },
    ));
    assert_eq!(again, [Msg::Exit(3, 5)]);
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n");

    // Another run reuses the name, and its first open never arrived. The
    // exit of the earlier run does not answer it: the program starts.
    let reused = open(Msg::Open(
        4,
        OpenSpec {
            exit_if_ended: true,
            run: Some(2),
            ..spec
        },
    ));
    assert!(
        matches!(reused.first(), Some(Msg::Attached(4, ..))),
        "{reused:?}"
    );
    assert!(matches!(reused.last(), Some(Msg::Exit(4, 5))), "{reused:?}");
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\nrun\n");
}

/// Logins with an authorized key do not count against the per-address
/// limit, so `exec --direct` can run more than eight commands a minute.
#[test]
fn direct_commands_are_not_rate_limited() {
    let s = setup(ServerConfig::default(), "");
    for i in 0..12 {
        let out = s.exec(&["--direct"], &["true"]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "command {i}: {}",
            text(&out.stderr)
        );
    }
}

/// An address over its attempt limit hears why, instead of a broken
/// handshake: unauthorized logins use up the limit here.
#[test]
fn a_busy_server_says_so() {
    let s = setup(ServerConfig::default(), "");
    let other = Paths::new(Some(s.root.join("stranger")));
    Identity::load_or_generate(&other.identity()).unwrap();
    cmdterm_remote::client::trust(&other, &s.address, |_, _| true).unwrap();
    let mut last = String::new();
    for _ in 0..12 {
        let error = match cmdterm_remote::client::connect(&other, &s.address) {
            Ok(_) => panic!("a stranger logged in"),
            Err(error) => error.to_string(),
        };
        last = error;
        if last.contains("too many attempts") {
            break;
        }
    }
    assert!(
        last.contains(cmdterm_remote::handshake::BUSY_MESSAGE),
        "{last}"
    );
}

/// Writes a stand-in for the firecracker binary: it serves the guest agent
/// on the vsock socket path the config file names.
fn fake_firecracker(dir: &Path) -> PathBuf {
    let script = dir.join("firecracker");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             # args: --api-sock PATH --config-file PATH\n\
             vmdir=$(dirname \"$4\")\n\
             echo booted >> \"{boots}\"\n\
             exec \"{BIN}\" guest --unix \"$vmdir/vsock.sock\"\n",
            boots = dir.join("boots").display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn vm_config(root: &Path) -> ServerConfig {
    std::fs::create_dir_all(root).unwrap();
    let firecracker = fake_firecracker(root);
    std::fs::write(root.join("base.ext4"), b"disk").unwrap();
    let config: FirecrackerConfig = serde_json::from_value(serde_json::json!({
        "binary": firecracker,
        "kernel": root.join("vmlinux"),
        "rootfs": root.join("base.ext4"),
        "state_dir": root.join("vms"),
        "boot_timeout_secs": 10,
    }))
    .unwrap();
    ServerConfig {
        offer_host: true,
        firecracker: Some(config),
        ..ServerConfig::default()
    }
}

/// The server answers `cmdterm-remote:projects` with the repositories in
/// its own `state.json`, and keys limited to VMs learn nothing.
#[test]
fn servers_share_the_projects_of_their_state() {
    let s = setup(ServerConfig::default(), "");
    let state = s.root.join("server").join("state.json");
    std::fs::write(
        &state,
        r#"{"projects": [
            {"id": 1, "name": "app", "env": {"kind": "local"}, "root": "/srv/app", "vcs": "git"},
            {"id": 2, "name": "far", "env": {"kind": "ssh", "host": "x"}, "root": "/a", "vcs": "git"}
        ]}"#,
    )
    .unwrap();
    let out = s.exec(&["--direct"], &[cmdterm_remote::projects::PROGRAM]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shared: Vec<cmdterm_remote::projects::SharedProject> =
        serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].root, Path::new("/srv/app"));

    let limited = setup(ServerConfig::default(), "vm-only");
    std::fs::copy(&state, limited.root.join("server").join("state.json")).unwrap();
    let out = limited.exec(&["--direct"], &[cmdterm_remote::projects::PROGRAM]);
    assert_ne!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

/// The app of the tests: its one sandbox is this machine without one.
struct OwnSandbox {
    /// Drops with what the command needed.
    ended: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl cmdterm_remote::projects::ProjectHost for OwnSandbox {
    fn list(&self) -> Vec<cmdterm_remote::projects::SharedProject> {
        Vec::new()
    }
    fn add(&self, _: cmdterm_remote::projects::SharedProject) -> Result<(), String> {
        Ok(())
    }
    fn remove(&self, _: &Path) -> Result<bool, String> {
        Ok(false)
    }
    fn configure(
        &self,
        _: &Path,
        _: cmdterm_remote::projects::ProjectConfig,
    ) -> Result<bool, String> {
        Ok(false)
    }
    fn sandbox(
        &self,
        ask: &cmdterm_env::HostedSandbox,
    ) -> Result<cmdterm_remote::projects::HostedRun, String> {
        // Input that arrives meanwhile waits.
        std::thread::sleep(Duration::from_millis(200));
        if !ask.worktree.is_dir() {
            return Err("there is no worktree".into());
        }
        Ok(cmdterm_remote::projects::HostedRun {
            env: cmdterm_env::Environment::Local,
            keep: (self.ended.lock().unwrap().take()).map(|ended| Box::new(ended) as _),
            questions: None,
        })
    }
    fn vars(&self, ask: &cmdterm_env::ProjectVars) -> Result<Vec<(String, String)>, String> {
        let here = ask.worktree.file_name().unwrap().to_string_lossy();
        Ok(vec![
            ("WHERE".into(), here.into_owned()),
            ("WHO".into(), "project".into()),
        ])
    }
    fn call(
        &self,
        call: cmdterm_remote::projects::Call,
        _: &std::sync::atomic::AtomicBool,
    ) -> Result<cmdterm_remote::projects::Answer, String> {
        match call.action {
            cmdterm_remote::projects::Action::SetVar { name, value } => {
                Ok(cmdterm_remote::projects::Answer {
                    status: 200,
                    // More than one message carries.
                    body: format!("{name}={}", value.repeat(1 << 20)),
                    ..Default::default()
                })
            }
            _ => Err("not that".into()),
        }
    }
}

/// The app that serves puts its project's variables into commands that ask
/// for them, in its sandbox or not, and answers calls. The command's own
/// variables win, and it never sees the one that asked.
#[test]
fn the_serving_app_gives_variables_and_answers_calls() {
    use cmdterm_remote::projects::{Action, Call};
    let s = setup(ServerConfig::default(), "");
    let root = cmdterm_env::canonicalize(&s.root).unwrap();
    let (key, value) = cmdterm_env::ProjectVars {
        project: root.clone(),
        worktree: root.join("wt"),
        names: Vec::new(),
    }
    .to_var();
    let ask = format!("{key}={value}");
    let script = "echo \"$WHERE $WHO [$CMDTERM_PROJECT_VARS]\"";
    let hosted = serde_json::to_string(&cmdterm_env::HostedSandbox {
        project: root.clone(),
        worktree: root.clone(),
        sockets: Vec::new(),
        sign: true,
    })
    .unwrap();
    let plain = ["sh", "-c", script];
    let sandboxed = [
        cmdterm_env::HOSTED_SANDBOX_PROGRAM,
        &hosted,
        "sh",
        "-c",
        script,
    ];
    let run = |vars: &[&str], command: &[&str]| {
        let mut options = vec!["--direct"];
        options.extend(vars.iter().flat_map(|var| ["--env", *var]));
        let out = s.exec(&options, command);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        text(&out.stdout)
    };
    let call = Call {
        project: root.clone(),
        action: Action::SetVar {
            name: "A".into(),
            value: "xy".into(),
        },
    };
    let calls = || {
        use std::io::Write;
        let mut child = Command::new(BIN)
            .arg("--config-dir")
            .arg(&s.client.config_dir)
            .args(["exec", "--target", &s.address, "--direct", "--"])
            .arg(cmdterm_remote::projects::CALL_PROGRAM)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let input = serde_json::to_vec(&call).unwrap();
        // A server without an app answers before it read this.
        let _ = child.stdin.take().unwrap().write_all(&input);
        child.wait_with_output().unwrap()
    };

    // Without an app there are none, and nobody takes the call.
    assert_eq!(run(&[&ask], &plain), "  []\n");
    let refused = calls();
    assert_ne!(refused.status.code(), Some(0));
    assert!(text(&refused.stderr).contains("no app"));

    s.server.set_project_host(std::sync::Arc::new(OwnSandbox {
        ended: std::sync::Mutex::new(None),
    }));
    assert_eq!(run(&[&ask], &plain), "wt project []\n");
    assert_eq!(run(&[&ask, "WHO=me"], &plain), "wt me []\n");
    assert_eq!(run(&[&ask, "WHO=me"], &sandboxed), "wt me []\n");
    assert_eq!(run(&["WHO=me"], &plain), " me []\n");
    // The client's signing proxy, which only commands that ask for it get.
    let signs = "test -S \"${CMDTERM_SIGN_PROXY#unix:}\" && echo signs || echo no";
    let sandboxed = [&sandboxed[..4], &[signs]].concat();
    assert_eq!(run(&[], &sandboxed), "signs\n");
    assert_eq!(run(&[], &["sh", "-c", signs]), "no\n");

    let out = calls();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let answer: cmdterm_remote::projects::Answer = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((answer.status, answer.body.len()), (200, 2 + (2 << 20)));
}

/// The app that serves says which sandbox a command of another device runs
/// in; a server without an app refuses instead of running it outside one.
#[test]
fn commands_run_in_the_sandbox_the_serving_app_names() {
    let s = setup(ServerConfig::default(), "");
    let sandbox = |worktree: &Path| {
        serde_json::to_string(&cmdterm_env::HostedSandbox {
            project: s.root.clone(),
            worktree: worktree.into(),
            sockets: Vec::new(),
            sign: false,
        })
        .unwrap()
    };
    let program = cmdterm_env::HOSTED_SANDBOX_PROGRAM;
    let script = "read line; echo \"$line $WHO in $PWD\"; exit 7";
    let run = |worktree: &Path| {
        use std::io::Write;
        let mut child = Command::new(BIN)
            .arg("--config-dir")
            .arg(&s.client.config_dir)
            .args(["exec", "--target", &s.address, "--direct"])
            .args(["--env", "WHO=me", "--", program, &sandbox(worktree)])
            .args(["sh", "-c", script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        (child.stdin.take().unwrap()).write_all(b"hello\n").unwrap();
        child.wait_with_output().unwrap()
    };
    let refused = run(&s.root);
    assert_eq!(refused.status.code(), Some(255));
    assert_eq!(text(&refused.stdout), "");

    let (ended, dropped) = std::sync::mpsc::channel();
    s.server.set_project_host(std::sync::Arc::new(OwnSandbox {
        ended: std::sync::Mutex::new(Some(ended)),
    }));
    let root = cmdterm_env::canonicalize(&s.root).unwrap();
    let out = run(&root);
    assert_eq!(out.status.code(), Some(7), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("hello me in {}\n", root.display())
    );
    assert_eq!(
        dropped.recv_timeout(Duration::from_secs(5)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );

    let missing = run(&s.root.join("missing"));
    assert_eq!(missing.status.code(), Some(255));
    assert!(text(&missing.stderr).contains("there is no worktree"));
}

/// A key's own options in `authorized_keys` beat `server.json`: `host`
/// reaches a server that offers only VMs, `no-projects` hides the projects
/// of one that shares them.
#[test]
fn key_options_override_the_server_config() {
    let closed = ServerConfig {
        offer_host: false,
        share_projects: false,
        ..ServerConfig::default()
    };
    let refused = setup(closed.clone(), "");
    let out = refused.exec(&["--direct"], &["true"]);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        text(&out.stderr).contains("only offers VMs"),
        "{}",
        text(&out.stderr)
    );

    let granted = setup(closed, "host,projects");
    let out = granted.exec(&["--direct"], &["sh", "-c", "echo on-host"]);
    assert_eq!(text(&out.stdout), "on-host\n", "{}", text(&out.stderr));
    let out = granted.exec(&["--direct"], &[cmdterm_remote::projects::PROGRAM]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let hidden = setup(ServerConfig::default(), "no-projects");
    let out = hidden.exec(&["--direct"], &[cmdterm_remote::projects::PROGRAM]);
    assert_ne!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    let out = hidden.exec(&["--direct"], &["true"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// A terminal in a VM that asks for signing and the SSH agent reaches the
/// key's signing proxy and agent on the server through the VM's vsock
/// socket.
#[test]
fn vm_commands_reach_the_signing_proxy_and_the_agent_on_the_server() {
    use std::io::Write;
    let fc_root = tempfile::tempdir().unwrap();
    let s = setup(vm_config(fc_root.path()), "");
    let out = s.exec(
        &["--vm", "ci", "--env", "CMDTERM_REMOTE_FORWARD=sign,agent"],
        &[
            "sh",
            "-c",
            "printf '%s\\n%s\\n%s\\n%s\\n' \"$GIT_CONFIG_KEY_1\" \"$CMDTERM_GUEST_FORWARD\" \
             \"$CMDTERM_SIGN_PROXY\" \"$SSH_AUTH_SOCK\"",
        ],
    );
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{stdout} {}", text(&out.stderr));
    assert_eq!(lines[..2], ["gpg.ssh.program", ""]);

    // The guest's port reaches the proxy, which wants its password.
    let port: u16 = lines[2].rsplit_once(':').unwrap().1.parse().unwrap();
    let mut proxy = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    proxy
        .write_all(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .unwrap();
    let mut answer = [0u8; 12];
    proxy.read_exact(&mut answer).unwrap();
    assert_eq!(&answer[..9], b"HTTP/1.1 ");

    // The guest's agent socket reaches the server's agent, which knows no
    // keys while no client answers.
    let mut agent = std::os::unix::net::UnixStream::connect(lines[3]).unwrap();
    cmdterm_env::ssh_agent::write_message(
        &mut agent,
        &[cmdterm_env::ssh_agent::REQUEST_IDENTITIES],
    )
    .unwrap();
    assert_eq!(
        cmdterm_env::ssh_agent::read_message(&mut agent)
            .unwrap()
            .unwrap(),
        cmdterm_env::ssh_agent::no_identities()
    );
}

#[test]
fn vm_channels_boot_once_and_keep_their_disk() {
    let fc_root = tempfile::tempdir().unwrap();
    let s = setup(vm_config(fc_root.path()), "vm-only");

    let host = s.exec(&["--direct"], &["true"]);
    assert_eq!(host.status.code(), Some(255));
    assert!(
        text(&host.stderr).contains("only use VMs"),
        "{}",
        text(&host.stderr)
    );

    let first = s.exec(&["--vm", "ci"], &["sh", "-c", "echo in-vm; exit 5"]);
    assert_eq!(text(&first.stdout), "in-vm\n", "{}", text(&first.stderr));
    assert_eq!(first.status.code(), Some(5));
    let second = s.exec(&["--vm", "ci", "--pty"], &["sh", "-c", "echo again"]);
    assert!(
        text(&second.stdout).contains("again"),
        "{}",
        text(&second.stderr)
    );

    let boots = std::fs::read_to_string(fc_root.path().join("boots")).unwrap();
    assert_eq!(boots.lines().count(), 1, "the VM was reused");
    let vms = fc_root.path().join("vms");
    let client_dir = std::fs::read_dir(&vms)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let vm_dir = client_dir.join("ci");
    assert_eq!(std::fs::read(vm_dir.join("rootfs.ext4")).unwrap(), b"disk");
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm.json")).unwrap()).unwrap();
    assert_eq!(config["machine-config"]["vcpu_count"], 2);

    let bad = s.exec(&["--vm", "../x"], &["true"]);
    assert!(
        text(&bad.stderr).contains("invalid VM name"),
        "{}",
        text(&bad.stderr)
    );
}

#[test]
fn servers_without_vms_say_so() {
    let s = setup(ServerConfig::default(), "");
    let out = s.exec(&["--direct", "--vm", "ci"], &["true"]);
    assert_eq!(out.status.code(), Some(255));
    assert!(
        text(&out.stderr).contains("does not offer VMs"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn local_vms_run_through_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let fc_root = dir.path().join("fc");
    let config = vm_config(&fc_root);
    let paths = Paths::new(Some(dir.path().join("cfg")));
    std::fs::create_dir_all(&paths.dir).unwrap();
    let fc = config.firecracker.unwrap();
    std::fs::write(
        paths.server_config(),
        serde_json::json!({
            "firecracker": {
                "binary": fc.binary,
                "kernel": fc.kernel,
                "images": { "dev": fc.rootfs },
                "state_dir": fc.state_dir,
                "boot_timeout_secs": 10,
            }
        })
        .to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(BIN)
            .arg("--config-dir")
            .arg(&paths.config_dir)
            .args(["exec", "--local-vm", "dev", "--"])
            .args(args)
            .output()
            .unwrap()
    };
    let first = run(&["sh", "-c", "echo local-vm; exit 4"]);
    assert_eq!(text(&first.stdout), "local-vm\n", "{}", text(&first.stderr));
    assert_eq!(first.status.code(), Some(4));
    assert!(run(&["true"]).status.success());
    assert!(fc_root.join("vms/local/dev/rootfs.ext4").exists());
    let boots = std::fs::read_to_string(fc_root.join("boots")).unwrap();
    assert_eq!(boots.lines().count(), 1);

    let fc = cmdterm_remote::server::ServerConfig::load(&paths)
        .unwrap()
        .firecracker
        .unwrap();
    let vms = cmdterm_remote::local::local_vms(&fc);
    assert_eq!(vms.len(), 1);
    assert_eq!(vms[0].name, "dev");

    // Stopping the daemon (SIGTERM) stops its VMs.
    assert!(cmdterm_remote::local::stop_vmd(&paths).unwrap());
    let socket = cmdterm_remote::local::vmd_socket(&paths);
    let deadline = Instant::now() + Duration::from_secs(15);
    while socket.exists() {
        assert!(Instant::now() < deadline, "daemon did not stop");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!cmdterm_remote::local::stop_vmd(&paths).unwrap());
    cmdterm_remote::local::delete_local_vm(&fc, "dev").unwrap();
    assert!(cmdterm_remote::local::local_vms(&fc).is_empty());
}

#[test]
fn local_vms_without_setup_explain_what_to_add() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .arg("--config-dir")
        .arg(dir.path())
        .args(["exec", "--local-vm", "dev", "--", "true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255));
    assert!(
        text(&out.stderr).contains("firecracker section"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_stopped_server_refuses_new_connections() {
    let s = setup(ServerConfig::default(), "");
    let (key, state) = cmdterm_remote::client::fetch_host_key(&s.client, &s.address).unwrap();
    assert_eq!(&key, s.server.public_key());
    assert_eq!(state, keys::HostTrust::Trusted);
    s.server.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::net::TcpStream::connect(&s.address).is_ok() {
        assert!(Instant::now() < deadline, "still accepting");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn server_config_edits_keep_other_fields_and_reject_bad_values() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(Some(dir.path().to_path_buf()));
    std::fs::create_dir_all(&paths.dir).unwrap();
    std::fs::write(
        paths.server_config(),
        r#"{"firecracker": {"kernel": "/k", "rootfs": "/r", "state_dir": "/s",
            "network": [{"tap": "fc-tap0"}]}}"#,
    )
    .unwrap();
    let config = ServerConfig::edit(&paths, |map| {
        map.insert("offer_host".into(), false.into());
        map["firecracker"]["vcpus"] = 4.into();
    })
    .unwrap();
    assert!(!config.offer_host);
    let fc = config.firecracker.unwrap();
    assert_eq!(fc.vcpus, 4);
    assert_eq!(fc.network[0].tap, "fc-tap0");
    let error = ServerConfig::edit(&paths, |map| {
        map.insert("offer_hots".into(), true.into());
    })
    .unwrap_err();
    assert!(error.to_string().contains("offer_hots"), "{error}");
    assert!(!ServerConfig::load(&paths).unwrap().offer_host);
}

/// A server can keep its vault on another server, which keeps each storing
/// server's entries apart and lets no client read them.
#[test]
fn a_server_keeps_its_vault_on_another() {
    use cmdterm_remote::client;
    use cmdterm_remote::vault::PROGRAM;
    let store = setup(ServerConfig::default(), "");
    let timeout = Duration::from_secs(20);
    let call = |paths: &Paths, address: &str, args: &[&str], input: &[u8]| {
        client::call(paths, address, PROGRAM, args, input, timeout).unwrap()
    };

    // Server a stores on the store server, with the storage option.
    let a_paths = Paths::new(Some(store.root.join("a")));
    let a_identity = Identity::load_or_generate(&a_paths.identity()).unwrap();
    keys::authorize(
        &Paths::new(Some(store.root.join("server"))).authorized_keys(),
        &format!("storage {}", a_identity.public().to_line("a")),
    )
    .unwrap();
    keys::trust_host(
        &a_paths.known_hosts(),
        &store.address,
        store.server.public_key(),
    )
    .unwrap();
    let config: ServerConfig =
        serde_json::from_value(serde_json::json!({"vault": {"remote": store.address}})).unwrap();
    let client_id = Identity::load(&store.client.identity()).unwrap();
    keys::authorize(&a_paths.authorized_keys(), &client_id.public().to_line("c")).unwrap();
    let a = Server::with_config(a_paths.clone(), a_identity, config);
    let a_address = a.spawn("127.0.0.1:0").unwrap().to_string();
    keys::trust_host(&store.client.known_hosts(), &a_address, a.public_key()).unwrap();

    // The client sets a secret on a, which a keeps on the store server.
    let secret = br#"{"value":"sk-delegated","hosts":["api.example"],"var":"API_KEY"}"#;
    let out = call(
        &store.client,
        &a_address,
        &["set", "secret", "/p", "api"],
        secret,
    );
    assert_eq!(out.code, 0, "{}", text(&out.stderr));
    let out = call(&store.client, &a_address, &["list", "secret", "/p"], b"");
    assert!(
        text(&out.stdout).contains("API_KEY"),
        "{}",
        text(&out.stderr)
    );
    assert!(!text(&out.stdout).contains("sk-delegated"));
    assert!(
        !a_paths.data.join("vault.redb").exists(),
        "a keeps no vault of its own"
    );

    // On the store server the entry is a's, under the client's key.
    let owner = client_id.public().short_id();
    let out = call(
        &a_paths,
        &store.address,
        &["store-get", &owner, "secret", "/p", "api"],
        b"",
    );
    assert!(
        text(&out.stdout).contains("sk-delegated"),
        "{}",
        text(&out.stderr)
    );
    // The store server's own client reads nothing, and sees no entries of a.
    let out = call(
        &store.client,
        &store.address,
        &["store-get", &owner, "secret", "/p", "api"],
        b"",
    );
    assert_ne!(out.code, 0);
    let out = call(
        &store.client,
        &store.address,
        &["list", "secret", "/p"],
        b"",
    );
    assert_eq!(text(&out.stdout), "[]");
    // Another storing server sees none of a's entries.
    let b_paths = Paths::new(Some(store.root.join("b")));
    let b_identity = Identity::load_or_generate(&b_paths.identity()).unwrap();
    keys::authorize(
        &Paths::new(Some(store.root.join("server"))).authorized_keys(),
        &format!("storage {}", b_identity.public().to_line("b")),
    )
    .unwrap();
    keys::trust_host(
        &b_paths.known_hosts(),
        &store.address,
        store.server.public_key(),
    )
    .unwrap();
    let out = call(
        &b_paths,
        &store.address,
        &["store-get", &owner, "secret", "/p", "api"],
        b"",
    );
    assert_eq!(text(&out.stdout), "null", "{}", text(&out.stderr));
    // A storage key runs nothing else.
    let shell = client::call(
        &a_paths,
        &store.address,
        "sh",
        &["-c", "echo hi"],
        b"",
        timeout,
    );
    assert!(shell.is_err(), "a storage key ran a command");
    a.shutdown();
}
