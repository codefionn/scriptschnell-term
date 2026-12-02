//! Machines connected through each other, like `ssh -J`.
//!
//! A target `a,b` reaches the server `b` through the server `a`: the client
//! runs `exec --target a -- cmdterm-remote:connect b`, and `a` connects to
//! `b` over TCP and carries the bytes ([`open`]). The client then runs the
//! handshake with `b` over that channel, so `a` passes on only ciphertext
//! and `b` checks the client's own key. Hops nest: `a,b,c` reaches `c`
//! through `a,b`. A Kubernetes cluster can so expose one machine and reach
//! the others by their Service names inside it.
//!
//! A server connects onwards for keys that may run commands on it, which
//! could open the same connection with a program of their own, unless
//! `server.json` sets `allow_jump` to false.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;

use cmdterm_env::Environment;

use crate::Paths;
use crate::exec::{Channel, Outbox};
use crate::proto::{Msg, OpenSpec};

/// The program whose open connects onwards to its first argument,
/// `host:port`.
pub const PROGRAM: &str = "cmdterm-remote:connect";
/// Chunks of input that wait for a slow target before the channel's
/// input waits too.
const PENDING: usize = 64;
const CHUNK: usize = 32 << 10;

/// `address` split into the machines it goes through and the last one:
/// `a,b,c` is `(Some("a,b"), "c")`.
pub fn split(address: &str) -> (Option<&str>, &str) {
    match address.rsplit_once(',') {
        Some((via, last)) => (Some(via), last),
        None => (None, address),
    }
}

/// Answers a [`PROGRAM`] open: connects to `spec.args[0]` and carries the
/// channel's bytes to it and back.
pub fn open(id: u32, spec: &OpenSpec, out: Outbox) -> Result<Box<dyn Channel>, String> {
    let target = spec
        .args
        .first()
        .filter(|target| !target.is_empty())
        .ok_or_else(|| format!("{PROGRAM} needs host:port"))?;
    let stream = crate::client::tcp_connect(target).map_err(|error| error.to_string())?;
    let _ = stream.set_nodelay(true);
    crate::transport::keep_alive(&stream);
    let mut reader = stream.try_clone().map_err(|error| error.to_string())?;
    let writer = stream.try_clone().map_err(|error| error.to_string())?;
    thread::spawn(move || {
        let mut buf = vec![0u8; CHUNK];
        let code = loop {
            match reader.read(&mut buf) {
                Ok(0) => break 0,
                Ok(n) => {
                    if out.send(Msg::Data(id, buf[..n].to_vec())).is_err() {
                        break 1;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break 1,
            }
        };
        let _ = out.send(Msg::Exit(id, code));
    });
    let (input, pending) = mpsc::sync_channel::<Vec<u8>>(PENDING);
    thread::spawn(move || {
        let mut writer = writer;
        while let Ok(data) = pending.recv() {
            if writer.write_all(&data).is_err() {
                break;
            }
        }
        let _ = writer.shutdown(Shutdown::Write);
    });
    Ok(Box::new(Connection {
        input: Some(input),
        stream,
    }))
}

struct Connection {
    /// Dropped to end the input once what waits is written.
    input: Option<mpsc::SyncSender<Vec<u8>>>,
    stream: TcpStream,
}

impl Channel for Connection {
    fn input(&mut self, data: Vec<u8>) {
        if let Some(input) = &self.input
            && input.send(data).is_err()
        {
            self.input = None;
        }
    }

    fn close_input(&mut self) {
        self.input = None;
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        self.input = None;
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// A TCP stream to `target` through the machine `via`, for the handshake
/// with `target`. It is one end of a loopback pair; the other end is
/// carried by `scriptschnell-term-remote exec --target VIA -- cmdterm-remote:connect
/// TARGET`, which shares the master of `via` like any command.
pub fn connect(paths: &Paths, via: &str, target: &str) -> io::Result<TcpStream> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let near = TcpStream::connect(listener.local_addr()?)?;
    // Only our own end may be the other side: another local program could
    // connect to the port first.
    let far = loop {
        let (stream, peer) = listener.accept()?;
        if peer == near.local_addr()? {
            break stream;
        }
    };
    drop(listener);
    let exe = std::env::current_exe()?;
    let mut command = Environment::Local.command(exe);
    if paths.single {
        command = command.arg("--config-dir").arg(&paths.config_dir);
    }
    let mut command = command
        .args(["exec", "--target", via, "--", PROGRAM, target])
        .to_std();
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    crate::sys::own_process_group(&mut command);
    let mut child = command.spawn()?;
    let mut to_child = child.stdin.take().expect("piped stdin");
    let mut from_child = child.stdout.take().expect("piped stdout");
    let mut far_read = far.try_clone()?;
    let far_write = far;
    // Plain read and write loops: `io::copy` between a socket and a pipe
    // splices on Linux and held the handshake's bytes back.
    thread::spawn(move || {
        pump(&mut far_read, &mut to_child);
        // Dropping stdin ends the channel's input.
    });
    thread::spawn(move || {
        let mut far_write = far_write;
        pump(&mut from_child, &mut far_write);
        let _ = far_write.shutdown(Shutdown::Both);
        let _ = child.wait();
    });
    Ok(near)
}

/// Copies `from` to `to` as bytes arrive, until either side ends.
fn pump(from: &mut impl Read, to: &mut impl Write) {
    let mut buf = vec![0u8; CHUNK];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                if to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn the_last_machine_is_reached_through_the_others() {
        assert_eq!(split("a:7722"), (None, "a:7722"));
        assert_eq!(split("a:7722,b:7722"), (Some("a:7722"), "b:7722"));
        assert_eq!(split("a:1,b:2,[::1]:3"), (Some("a:1,b:2"), "[::1]:3"));
    }
}
