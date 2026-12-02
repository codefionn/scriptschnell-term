//! A filtering SSH agent: terminals on a scriptschnell-term server reach
//! the SSH agent of the user's own machine through it, for logins and for
//! `ssh-keygen -Y sign` signatures with the keys there.
//!
//! The server listens on a Unix socket that `SSH_AUTH_SOCK` names in those
//! terminals and passes two requests on to the client app: the list of keys
//! (`SSH_AGENTC_REQUEST_IDENTITIES`) and a signature
//! (`SSH_AGENTC_SIGN_REQUEST`). Everything else, such as adding or removing
//! keys, locking the agent or extensions, fails there. The app answers the
//! list from its agent and asks under [`SSH_AGENT_GUARD`](crate::SSH_AGENT_GUARD) before each
//! signature, naming the key and what it signs: a login as a user, or a
//! signature in a namespace such as `git` ([`answer_here`]).
//!
//! The agent protocol (draft-miller-ssh-agent) frames each message as a
//! `u32` length, big-endian, then the message: a type byte and its
//! contents. The functions here take and return messages without the
//! length.

use std::io::{self, Read, Write};

use crate::proxy::{Approvals, GuardMode, GuardRule};

pub const FAILURE: u8 = 5;
pub const REQUEST_IDENTITIES: u8 = 11;
pub const IDENTITIES_ANSWER: u8 = 12;
pub const SIGN_REQUEST: u8 = 13;
/// The longest message either side takes.
pub const MAX_MESSAGE: usize = 256 * 1024;

/// The answer to every request the agent does not take.
pub fn failure() -> Vec<u8> {
    vec![FAILURE]
}

/// The list of keys with none in it.
pub fn no_identities() -> Vec<u8> {
    vec![IDENTITIES_ANSWER, 0, 0, 0, 0]
}

/// What a request asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Request<'a> {
    Identities,
    /// A signature of `data` with the key whose public blob is `key`.
    Sign {
        key: &'a [u8],
        data: &'a [u8],
    },
    /// Anything else, which fails.
    Other,
}

/// What `message` asks for.
pub fn parse_request(message: &[u8]) -> Request<'_> {
    match message.split_first() {
        Some((&REQUEST_IDENTITIES, [])) => Request::Identities,
        Some((&SIGN_REQUEST, rest)) => {
            let mut reader = Reader(rest);
            match (reader.string(), reader.string(), reader.u32()) {
                (Some(key), Some(data), Some(_flags)) => Request::Sign { key, data },
                _ => Request::Other,
            }
        }
        _ => Request::Other,
    }
}

/// What a signature is for.
#[derive(Debug, PartialEq, Eq)]
pub enum Purpose {
    /// A login (`SSH_MSG_USERAUTH_REQUEST`) as `user`.
    Login { user: String },
    /// An `ssh-keygen -Y sign` signature (`SSHSIG`) in `namespace`.
    Signature { namespace: String },
    /// Data of another kind.
    Other,
}

/// What `data`, the data of a sign request, is for.
pub fn purpose(data: &[u8]) -> Purpose {
    let text = |bytes: &[u8]| -> String {
        String::from_utf8_lossy(bytes)
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect()
    };
    if let Some(rest) = data.strip_prefix(b"SSHSIG") {
        return match Reader(rest).string() {
            Some(namespace) => Purpose::Signature {
                namespace: text(namespace),
            },
            None => Purpose::Other,
        };
    }
    let mut reader = Reader(data);
    let _session = reader.string();
    match (reader.byte(), reader.string()) {
        (Some(50), Some(user)) => Purpose::Login { user: text(user) },
        _ => Purpose::Other,
    }
}

/// Reads one message. `None` when the stream ends between messages.
pub fn read_message(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0u8; 4];
    let mut filled = 0;
    while filled < length.len() {
        match input.read(&mut length[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "an agent message of a bad length",
        ));
    }
    let mut message = vec![0u8; length];
    input.read_exact(&mut message)?;
    Ok(Some(message))
}

/// Writes one message.
pub fn write_message(output: &mut impl Write, message: &[u8]) -> io::Result<()> {
    let mut framed = Vec::with_capacity(4 + message.len());
    framed.extend_from_slice(&(message.len() as u32).to_be_bytes());
    framed.extend_from_slice(message);
    output.write_all(&framed)?;
    output.flush()
}

/// Answers `message`, which a terminal on another machine sent that
/// machine's filtering agent, with this machine's SSH agent: the list of
/// keys as it is, and a signature after asking under `guard`, the
/// [`SSH_AGENT_GUARD`](crate::SSH_AGENT_GUARD) with the user's mode (`None` when it allows),
/// through `approvals` in `scope`. Every other request, and every one the
/// agent cannot be reached for, gets [`FAILURE`].
pub fn answer_here(
    message: &[u8],
    guard: Option<&GuardRule>,
    approvals: Option<&Approvals>,
    scope: Option<&str>,
) -> Vec<u8> {
    answer_with(message, guard, approvals, scope, &mut |message| {
        let mut agent = connect()?;
        write_message(&mut agent, message)?;
        read_message(&mut agent)?.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    })
}

/// [`answer_here`] with `agent` in place of this machine's agent.
fn answer_with(
    message: &[u8],
    guard: Option<&GuardRule>,
    approvals: Option<&Approvals>,
    scope: Option<&str>,
    agent: &mut dyn FnMut(&[u8]) -> io::Result<Vec<u8>>,
) -> Vec<u8> {
    match parse_request(message) {
        Request::Identities => agent(message).unwrap_or_else(|_| failure()),
        Request::Sign { key, data } => {
            if let Some(guard) = guard {
                let label = agent(&[REQUEST_IDENTITIES])
                    .ok()
                    .and_then(|list| comment_of(&list, key))
                    .unwrap_or_else(|| key_label(key));
                let (target, detail) = match purpose(data) {
                    Purpose::Login { user } => ("login", Some(user)),
                    Purpose::Signature { namespace } => ("signature", Some(namespace)),
                    Purpose::Other => ("data", None),
                };
                let allowed = match guard.mode {
                    GuardMode::Allow => true,
                    GuardMode::Block => false,
                    GuardMode::Ask => approvals.is_some_and(|approvals| {
                        approvals.ask_noting(guard, scope, &label, "ssh", target, detail)
                    }),
                };
                if !allowed {
                    return failure();
                }
            }
            agent(message).unwrap_or_else(|_| failure())
        }
        Request::Other => failure(),
    }
}

/// The comment the agent's list of keys `list` gives the key `key`, when
/// it has one.
fn comment_of(list: &[u8], key: &[u8]) -> Option<String> {
    let (&IDENTITIES_ANSWER, rest) = list.split_first()? else {
        return None;
    };
    let mut reader = Reader(rest);
    let count = reader.u32()?;
    for _ in 0..count.min(1024) {
        let (blob, comment) = (reader.string()?, reader.string()?);
        if blob == key {
            let comment = String::from_utf8_lossy(comment).trim().to_owned();
            return (!comment.is_empty()).then(|| format!("{} {comment}", key_type(key)));
        }
    }
    None
}

/// A key's type, such as `ssh-ed25519`.
fn key_type(key: &[u8]) -> String {
    Reader(key)
        .string()
        .map(|kind| String::from_utf8_lossy(kind).into_owned())
        .unwrap_or_else(|| "key".to_owned())
}

/// A key without a comment: its type and the end of its blob in base64.
fn key_label(key: &[u8]) -> String {
    use base64::Engine;
    let blob = base64::engine::general_purpose::STANDARD.encode(key);
    let tail = &blob[blob.len().saturating_sub(12)..];
    format!("{} ...{tail}", key_type(key))
}

/// This machine's SSH agent: `SSH_AUTH_SOCK`.
#[cfg(unix)]
fn connect() -> io::Result<std::os::unix::net::UnixStream> {
    let path = std::env::var_os("SSH_AUTH_SOCK")
        .filter(|path| !path.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "SSH_AUTH_SOCK is not set"))?;
    let stream = std::os::unix::net::UnixStream::connect(path)?;
    // A security key may wait for a touch.
    stream.set_read_timeout(Some(std::time::Duration::from_secs(120)))?;
    Ok(stream)
}

/// This machine's SSH agent: the pipe of Windows' OpenSSH agent.
#[cfg(windows)]
fn connect() -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(r"\\.\pipe\openssh-ssh-agent")
}

/// Reads the agent protocol's types.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    fn u32(&mut self) -> Option<u32> {
        let (head, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_be_bytes(*head))
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let length = self.u32()? as usize;
        if length > self.0.len() {
            return None;
        }
        let (value, rest) = self.0.split_at(length);
        self.0 = rest;
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SSH_AGENT_GUARD;
    use std::sync::Arc;

    fn string(out: &mut Vec<u8>, value: &[u8]) {
        out.extend_from_slice(&(value.len() as u32).to_be_bytes());
        out.extend_from_slice(value);
    }

    fn key() -> Vec<u8> {
        let mut key = Vec::new();
        string(&mut key, b"ssh-ed25519");
        string(&mut key, &[7; 32]);
        key
    }

    fn sign_request(data: &[u8]) -> Vec<u8> {
        let mut message = vec![SIGN_REQUEST];
        string(&mut message, &key());
        string(&mut message, data);
        message.extend_from_slice(&0u32.to_be_bytes());
        message
    }

    fn login(user: &str) -> Vec<u8> {
        let mut data = Vec::new();
        string(&mut data, &[1; 32]);
        data.push(50);
        string(&mut data, user.as_bytes());
        string(&mut data, b"ssh-connection");
        string(&mut data, b"publickey");
        data
    }

    /// An agent that holds `key()` as "me@laptop" and signs everything,
    /// and counts the signatures.
    fn agent(signed: &mut usize) -> impl FnMut(&[u8]) -> io::Result<Vec<u8>> + '_ {
        move |message| match message.first() {
            Some(&REQUEST_IDENTITIES) => {
                let mut list = vec![IDENTITIES_ANSWER];
                list.extend_from_slice(&1u32.to_be_bytes());
                string(&mut list, &key());
                string(&mut list, b"me@laptop");
                Ok(list)
            }
            Some(&SIGN_REQUEST) => {
                *signed += 1;
                Ok(vec![14, 1, 2, 3])
            }
            _ => Ok(failure()),
        }
    }

    fn guard() -> GuardRule {
        crate::builtin_guards()
            .into_iter()
            .find(|g| g.id == SSH_AGENT_GUARD)
            .unwrap()
    }

    #[test]
    fn requests_and_purposes_are_read() {
        assert_eq!(parse_request(&[REQUEST_IDENTITIES]), Request::Identities);
        assert_eq!(parse_request(&[17]), Request::Other);
        assert_eq!(parse_request(&[SIGN_REQUEST, 0, 0]), Request::Other);
        let message = sign_request(&login("git"));
        let Request::Sign { key: blob, data } = parse_request(&message) else {
            panic!("not a signature");
        };
        assert_eq!(blob, &key()[..]);
        assert_eq!(purpose(data), Purpose::Login { user: "git".into() });
        let mut sshsig = b"SSHSIG".to_vec();
        string(&mut sshsig, b"git");
        assert_eq!(
            purpose(&sshsig),
            Purpose::Signature {
                namespace: "git".into()
            }
        );
        assert_eq!(purpose(b"hello"), Purpose::Other);

        let mut stream = Vec::new();
        write_message(&mut stream, &message).unwrap();
        let mut input = io::Cursor::new(stream);
        assert_eq!(read_message(&mut input).unwrap(), Some(message));
        assert_eq!(read_message(&mut input).unwrap(), None);
        let mut huge = io::Cursor::new(u32::MAX.to_be_bytes().to_vec());
        assert!(read_message(&mut huge).is_err());
    }

    #[test]
    fn signatures_ask_and_name_the_key_by_its_comment() {
        let mut signed = 0;
        let message = sign_request(&login("git"));
        // Without anyone to ask, the guard refuses.
        let refused = answer_with(
            &message,
            Some(&guard()),
            None,
            None,
            &mut agent(&mut signed),
        );
        assert_eq!(refused, failure());
        assert_eq!(signed, 0);

        let approvals = Arc::new(Approvals::new(|| {}));
        let asking = Arc::clone(&approvals);
        let asked = std::thread::spawn(move || {
            for _ in 0..250 {
                if let Some(question) = asking.pending().first().cloned() {
                    asking.answer(question.id, true);
                    return Some(question);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            None
        });
        let answer = answer_with(
            &message,
            Some(&guard()),
            Some(&approvals),
            Some("remote:s:"),
            &mut agent(&mut signed),
        );
        let question = asked.join().unwrap().expect("no question came");
        assert_eq!(answer, vec![14, 1, 2, 3]);
        assert_eq!(signed, 1);
        assert_eq!(question.host, "ssh-ed25519 me@laptop");
        assert_eq!(question.target, "login");
        assert_eq!(question.detail.as_deref(), Some("git"));

        // The list passes; other requests fail without reaching the agent.
        let list = answer_with(
            &[REQUEST_IDENTITIES],
            None,
            None,
            None,
            &mut agent(&mut signed),
        );
        assert_eq!(list[0], IDENTITIES_ANSWER);
        let remove_all = [19];
        assert_eq!(
            answer_with(&remove_all, None, None, None, &mut agent(&mut signed)),
            failure()
        );
        // A key without a comment is named by its type and blob.
        assert!(key_label(&key()).starts_with("ssh-ed25519 ..."));
    }
}
