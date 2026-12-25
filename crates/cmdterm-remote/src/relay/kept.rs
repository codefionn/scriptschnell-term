//! Relays that stay with a session.
//!
//! A sandbox binds the relay's socket when it starts and keeps that one: a
//! new socket at the same path never shows in it. So the relay of a
//! session ([`OpenSpec::session`]) keeps listening while no client is
//! connected, and the next client of the session that opens the same path
//! takes it over. A newer client takes it from an older one, whose
//! connection may have died without the server noticing yet.
//!
//! Meanwhile a connection to the socket ends at once, so a program that
//! asks the app something fails quickly instead of waiting for a client
//! that may stay away for days. The relay goes with its session.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use super::{CLOSE, Decoder, Frame, OPEN, READY};
use crate::exec::{Channel, OUTBOX_DEPTH, Outbox};
use crate::proto::{Msg, OpenSpec};
use crate::session::Sessions;

/// How often a frame for a client that does not take it checks whether
/// another client came.
const RECHECK: Duration = Duration::from_millis(20);

/// What names a kept relay. Only opens that name all of it reach it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    owner: String,
    session: String,
    vm: String,
    path: String,
}

/// The relays of a server's sessions.
#[derive(Default)]
pub(crate) struct Relays {
    map: Mutex<HashMap<Key, Arc<Kept>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Relays {
    /// Ends the relays of `owner`'s session `session`.
    pub(crate) fn end(&self, owner: &str, session: &str) {
        self.end_where(|key| key.owner == owner && key.session == session);
    }

    pub(crate) fn end_all(&self) {
        self.end_where(|_| true);
    }

    fn end_where(&self, ends: impl Fn(&Key) -> bool) {
        let mut ended = Vec::new();
        lock(&self.map).retain(|key, kept| {
            let keep = !ends(key);
            if !keep {
                ended.push(kept.clone());
            }
            keep
        });
        for kept in ended {
            lock(&kept.channel).kill();
        }
    }

    /// Ends `kept`, if it still is the relay of `key`.
    fn remove(&self, key: &Key, kept: &Arc<Kept>) {
        let mut map = lock(&self.map);
        if !map.get(key).is_some_and(|k| Arc::ptr_eq(k, kept)) {
            return;
        }
        map.remove(key);
        // Under the lock: whoever finds the relay gone from the map, such as
        // [`Self::end`], finds its socket gone too.
        lock(&kept.channel).kill();
    }
}

/// Opens relay channel `id` of `owner` for `spec`, which names a session:
/// takes over the relay the session has at that path, else `start` starts
/// one. The caller checks that the client may use `spec.vm`.
pub(crate) fn open(
    sessions: &Arc<Sessions>,
    owner: &str,
    id: u32,
    spec: &OpenSpec,
    out: Outbox,
    start: impl FnOnce(&OpenSpec, Outbox) -> Result<Box<dyn Channel>, String>,
) -> Result<Box<dyn Channel>, String> {
    let key = Key {
        owner: owner.to_owned(),
        session: spec.session.clone(),
        vm: spec.vm.clone(),
        path: spec.args.first().cloned().unwrap_or_default(),
    };
    let relays = sessions.relays();
    let known = lock(&relays.map).get(&key).cloned();
    let kept = match known {
        Some(kept) => kept,
        None => {
            let mut inner = spec.clone();
            inner.session.clear();
            let (inner_out, rx) = mpsc::sync_channel(OUTBOX_DEPTH);
            // Fails when the path is taken, also by a client that opens
            // the same relay right now.
            let channel = start(&inner, inner_out)?;
            let kept = Arc::new(Kept {
                state: Mutex::default(),
                channel: Mutex::new(channel),
            });
            lock(&relays.map).insert(key.clone(), kept.clone());
            let (pump, pump_key) = (kept.clone(), key.clone());
            let sessions = Arc::downgrade(sessions);
            thread::spawn(move || {
                pump.pump(&rx);
                if let Some(sessions) = sessions.upgrade() {
                    sessions.relays().remove(&pump_key, &pump);
                }
            });
            kept
        }
    };
    let generation = kept.attach(id, &out);
    Ok(Box::new(Handle {
        sessions: Arc::downgrade(sessions),
        key,
        kept,
        generation,
        decoder: Decoder::default(),
    }))
}

struct Kept {
    state: Mutex<State>,
    /// The relay itself ([`super::open`]), on the host or in a VM. Never
    /// locked while `state` is.
    channel: Mutex<Box<dyn Channel>>,
}

#[derive(Default)]
struct State {
    /// Bumped by every attach and detach. Handles of an older one do
    /// nothing.
    generation: u64,
    client: Option<(u32, Outbox)>,
    /// The relay listens.
    ready: bool,
    /// The relay ended by itself, with this message on channel 0.
    ended: Option<Msg>,
    /// The connections the client carries.
    conns: HashMap<u32, Ends>,
}

/// Which ends of a connection sent [`CLOSE`].
#[derive(Clone, Copy, Default)]
struct Ends {
    program: bool,
    client: bool,
}

impl Kept {
    /// Makes channel `id` on `out` the relay's client. Returns its
    /// generation.
    fn attach(&self, id: u32, out: &Outbox) -> u64 {
        let (generation, left) = {
            let mut state = lock(&self.state);
            state.generation += 1;
            state.client = Some((id, out.clone()));
            let first = match &state.ended {
                Some(ended) => Some(ended.clone().with_channel(id)),
                None => (state.ready).then(|| Msg::Data(id, Frame::encode(READY, 0, &[]))),
            };
            // Under the lock, so no connection comes before READY. The
            // queue of a channel that opens is empty and takes it at once.
            if let Some(msg) = first {
                let _ = out.try_send(msg);
            }
            (state.generation, std::mem::take(&mut state.conns))
        };
        self.close(left);
        generation
    }

    /// Takes the client of `generation` away. False when another one came.
    fn detach(&self, generation: u64) -> bool {
        let left = {
            let mut state = lock(&self.state);
            if state.generation != generation {
                return false;
            }
            state.generation += 1;
            state.client = None;
            std::mem::take(&mut state.conns)
        };
        self.close(left);
        true
    }

    /// Ends the connections a client that is gone carried.
    fn close(&self, conns: HashMap<u32, Ends>) {
        let open: Vec<u32> = (conns.into_iter())
            .filter(|(_, ends)| !ends.client)
            .map(|(conn, _)| conn)
            .collect();
        if open.is_empty() {
            return;
        }
        let mut channel = lock(&self.channel);
        for conn in open {
            channel.input(Frame::encode(CLOSE, conn, &[]));
        }
    }

    /// Passes the relay's frames to the client there is, until the relay
    /// ends.
    fn pump(&self, rx: &Receiver<Msg>) {
        let mut decoder = Decoder::default();
        let mut end = Msg::Exit(0, 0);
        'relay: for msg in rx {
            match msg {
                Msg::Data(_, data) => decoder.push(&data),
                Msg::Exit(..) | Msg::OpenFailed(..) => {
                    end = msg;
                    break;
                }
                _ => continue,
            }
            loop {
                match decoder.next_frame() {
                    Ok(Some(frame)) => self.pass(&frame),
                    Ok(None) => break,
                    Err(_) => break 'relay,
                }
            }
        }
        let client = {
            let mut state = lock(&self.state);
            state.ended = Some(end.clone());
            state.client.clone()
        };
        if let Some((id, out)) = client {
            let _ = out.try_send(end.with_channel(id));
        }
    }

    fn pass(&self, frame: &Frame) {
        let (generation, id, out) = {
            let mut state = lock(&self.state);
            if frame.kind == READY {
                state.ready = true;
            }
            let generation = state.generation;
            let Some((id, out)) = state.client.clone() else {
                drop(state);
                if frame.kind == OPEN {
                    lock(&self.channel).input(Frame::encode(CLOSE, frame.conn, &[]));
                }
                return;
            };
            match frame.kind {
                READY => {}
                OPEN => {
                    state.conns.insert(frame.conn, Ends::default());
                }
                kind => {
                    // Without an entry an earlier client carried it.
                    let Some(ends) = state.conns.get_mut(&frame.conn) else {
                        return;
                    };
                    if kind == CLOSE {
                        ends.program = true;
                        if ends.client {
                            state.conns.remove(&frame.conn);
                        }
                    }
                }
            }
            (generation, id, out)
        };
        // Not under the lock, and only while this client is the one: its
        // connection may be dead and take nothing for half a minute.
        let mut msg = Msg::Data(id, Frame::encode(frame.kind, frame.conn, &frame.data));
        loop {
            msg = match out.try_send(msg) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => return,
                Err(TrySendError::Full(msg)) => msg,
            };
            thread::sleep(RECHECK);
            if lock(&self.state).generation != generation {
                return;
            }
        }
    }
}

/// A connection's view of a kept relay. Closing it detaches.
struct Handle {
    sessions: std::sync::Weak<Sessions>,
    key: Key,
    kept: Arc<Kept>,
    generation: u64,
    decoder: Decoder,
}

impl Handle {
    /// Notes the client's `frame`. False when the relay has another client
    /// or the connection is not this client's.
    fn takes(&self, frame: &Frame) -> bool {
        let mut state = lock(&self.kept.state);
        if state.generation != self.generation {
            return false;
        }
        let Some(ends) = state.conns.get_mut(&frame.conn) else {
            return false;
        };
        if frame.kind == CLOSE {
            ends.client = true;
            if ends.program {
                state.conns.remove(&frame.conn);
            }
        }
        true
    }
}

impl Channel for Handle {
    fn input(&mut self, data: Vec<u8>) {
        self.decoder.push(&data);
        loop {
            match self.decoder.next_frame() {
                Ok(Some(frame)) => {
                    if self.takes(&frame) {
                        let bytes = Frame::encode(frame.kind, frame.conn, &frame.data);
                        lock(&self.kept.channel).input(bytes);
                    }
                }
                Ok(None) => return,
                // Nothing after a bad frame can be read either. The relay
                // stays for the next client.
                Err(_) => {
                    self.decoder = Decoder::default();
                    let client = lock(&self.kept.state).client.clone();
                    if self.kept.detach(self.generation)
                        && let Some((id, out)) = client
                    {
                        let _ = out.send(Msg::Exit(id, 1));
                    }
                    return;
                }
            }
        }
    }

    fn close_input(&mut self) {}

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        if !self.kept.detach(self.generation) {
            return;
        }
        if let Some(sessions) = self.sessions.upgrade()
            && !sessions.runs(&self.key.owner, &self.key.session)
        {
            sessions.relays().remove(&self.key, &self.kept);
        }
    }
}

// They connect to Unix sockets and drive `sh`.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::exec;
    use crate::relay::{DATA, PROGRAM};
    use crate::sys::UnixStream;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::time::Instant;

    struct Client {
        channel: Box<dyn Channel>,
        rx: Receiver<Msg>,
        decoder: Decoder,
    }

    impl Client {
        fn open(sessions: &Arc<Sessions>, id: u32, path: &Path) -> Self {
            let spec = OpenSpec {
                program: PROGRAM.into(),
                args: vec![path.to_string_lossy().into_owned()],
                session: "s".into(),
                ..OpenSpec::default()
            };
            let (out, rx) = mpsc::sync_channel(OUTBOX_DEPTH);
            let channel = open(sessions, "me", id, &spec, out, |spec, out| {
                exec::open_local(0, spec, out)
            })
            .unwrap();
            let mut client = Self {
                channel,
                rx,
                decoder: Decoder::default(),
            };
            assert_eq!(client.next().kind, READY);
            client
        }

        fn next(&mut self) -> Frame {
            loop {
                if let Some(frame) = self.decoder.next_frame().unwrap() {
                    return frame;
                }
                match self.rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                    Msg::Data(_, data) => self.decoder.push(&data),
                    other => panic!("unexpected {other:?}"),
                }
            }
        }

        /// Answers one connection to `path` through this client.
        fn answers(&mut self, path: &Path) {
            let mut program = connect(path);
            let conn = self.next();
            assert_eq!(conn.kind, OPEN);
            program.write_all(b"ping").unwrap();
            let data = self.next();
            assert_eq!((data.kind, data.data.as_slice()), (DATA, &b"ping"[..]));
            (self.channel).input(Frame::encode(DATA, conn.conn, b"pong"));
            (self.channel).input(Frame::encode(CLOSE, conn.conn, &[]));
            let mut reply = Vec::new();
            program.read_to_end(&mut reply).unwrap();
            assert_eq!(reply, b"pong");
            drop(program);
            assert_eq!(self.next().kind, CLOSE);
        }
    }

    fn connect(path: &Path) -> UnixStream {
        let stream = UnixStream::connect(path).unwrap();
        (stream.set_read_timeout(Some(Duration::from_secs(5)))).unwrap();
        stream
    }

    /// A session `s` of `me` that runs until its input ends in a line.
    fn session(sessions: &Arc<Sessions>) -> (Box<dyn Channel>, Receiver<Msg>) {
        let spec = OpenSpec {
            pty: Some((40, 10)),
            program: "sh".into(),
            args: vec!["-c".into(), "read line".into()],
            session: "s".into(),
            ..OpenSpec::default()
        };
        let (out, rx) = mpsc::sync_channel(OUTBOX_DEPTH);
        let channel = sessions
            .open("me", 1, &spec, out, |spec, out| {
                exec::open_local(0, spec, out)
            })
            .unwrap();
        (channel, rx)
    }

    fn wait_until_gone(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while path.exists() {
            assert!(Instant::now() < deadline, "the socket stayed");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The socket a sandbox bound is the one the next client serves, and
    /// without a client a connection ends at once.
    #[test]
    fn a_sessions_relay_waits_for_the_next_client_on_the_same_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay.sock");
        let sessions = Sessions::new(None);
        let mut first = Client::open(&sessions, 2, &path);
        let (mut shell, _output) = session(&sessions);
        let inode = std::fs::metadata(&path).unwrap().ino();
        first.answers(&path);

        // One connection is open when the client goes.
        let mut open = connect(&path);
        assert_eq!(first.next().kind, OPEN);
        first.channel.kill();
        shell.kill();
        let mut rest = Vec::new();
        assert_eq!(open.read_to_end(&mut rest).unwrap(), 0);
        let mut alone = connect(&path);
        assert_eq!(alone.read_to_end(&mut rest).unwrap(), 0);

        let mut second = Client::open(&sessions, 3, &path);
        second.answers(&path);
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
        // One that comes before the server noticed the last one's death.
        let mut third = Client::open(&sessions, 4, &path);
        third.answers(&path);
        second.channel.kill();
        third.answers(&path);

        // It goes with the session, also with a client.
        let (mut shell, _output) = session(&sessions);
        shell.input(b"done\r".to_vec());
        wait_until_gone(&path);
    }

    /// Without its session a relay ends with its client, as when the
    /// connection dropped before the session started.
    #[test]
    fn a_relay_without_its_session_ends_with_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay.sock");
        let sessions = Sessions::new(None);
        let mut client = Client::open(&sessions, 1, &path);
        client.channel.kill();
        assert!(!path.exists());
        let mut again = Client::open(&sessions, 2, &path);
        again.answers(&path);
        sessions.stop_all();
        assert!(!path.exists());
    }
}
