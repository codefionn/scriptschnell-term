//! Pairing two machines with a short code instead of copying public keys.
//!
//! One machine shows a [`Code`] of 12 Crockford base32 characters, such as
//! `AB-CDEFG-HJKMN`, and the user types it on the other. The first two
//! characters are a public id: the client sends them in clear so the server
//! knows which pending code is meant. The other ten are the secret, 50 bits.
//!
//! The client connects with the hybrid handshake as usual. The connection is
//! encrypted but neither side trusts the other's key yet. Inside it the two
//! sides run SPAKE2 (Ed25519 group) with the secret as password: the client
//! is side A, the server side B, and their identities are the client's and
//! the server's key fingerprints ([`crate::keys::PublicKey::fingerprint`]).
//! The server answers the client's message with its own and a confirmation,
//! the client checks it and answers with its confirmation, and the server
//! checks that. Both confirmations are SHA3-256 over a label, the SPAKE2 key
//! and the whole transcript (both messages and both fingerprints). Only then
//! does either side trust the other's key.
//!
//! # Why a 50-bit secret is enough
//!
//! SPAKE2 gives nothing to guess offline. A recorded exchange does not let an
//! eavesdropper test codes, because the SPAKE2 key depends on a Diffie-Hellman
//! secret it does not have. A party that runs the exchange itself with a
//! guessed code learns whether that one guess was right, and nothing about
//! the other codes. So every guess costs one exchange with the server, and
//! [`CodeStore`] gives each code a few attempts and a short lifetime. With
//! 5 attempts on 2^50 secrets, the chance to get in is about 2^-48.
//!
//! The server must take the attempt before it answers ([`CodeStore::attempt`]),
//! not after the client's confirmation fails: the server's confirmation
//! already tells the client whether its guess was right, and a client that
//! then hangs up would otherwise never count as a failure.
//!
//! # Why the fingerprints are bound
//!
//! Both fingerprints go into SPAKE2 as identities and into the confirmations.
//! A party in the middle that terminates the handshake on both sides shows
//! each side its own key, so the client sees a different server fingerprint
//! than the server uses as its own, and the server a different client
//! fingerprint. The two sides then derive different keys and confirmations,
//! and the exchange fails. Knowing the code would not help it either: the
//! fingerprints are part of the transcript, so it cannot pass one side's
//! messages on to the other. All it can do is guess the code against each
//! side, once per attempt. A successful exchange therefore proves that the
//! peer knows the code and holds the key whose fingerprint both sides used.

use std::fmt;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha3::{Digest as _, Sha3_256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use zeroize::Zeroizing;

/// Crockford base32: digits and letters without I, L, O and U.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// Characters of the public id.
pub const ID_LEN: usize = 2;
/// Characters of the secret, 5 bits each.
pub const SECRET_LEN: usize = 10;
/// Attempts a new code allows before it is removed.
pub const DEFAULT_ATTEMPTS: u8 = 5;

const SERVER_LABEL: &[u8] = b"cmdterm-pair-v1 server";
const CLIENT_LABEL: &[u8] = b"cmdterm-pair-v1 client";

/// A pairing code: a public id and a secret, both Crockford base32 in upper
/// case. Shown as `AB-CDEFG-HJKMN`.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    pub id: String,
    pub secret: String,
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (first, second) = self.secret.split_at(self.secret.len().min(5));
        write!(f, "{}-{first}-{second}", self.id)
    }
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Code")
            .field("id", &self.id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// A new code with a random id and secret.
pub fn new_code() -> io::Result<Code> {
    Ok(Code {
        id: random_chars(ID_LEN)?,
        secret: random_chars(SECRET_LEN)?,
    })
}

/// `len` random characters of [`ALPHABET`]. 256 is a multiple of 32, so
/// the low five bits of each byte are uniform.
fn random_chars(len: usize) -> io::Result<String> {
    let mut bytes = Zeroizing::new(vec![0u8; len]);
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes
        .iter()
        .map(|b| ALPHABET[usize::from(b & 31)] as char)
        .collect())
}

/// Reads a code as the user typed it: any case, with or without spaces and
/// dashes. O reads as 0, I and L as 1. Anything else outside the alphabet,
/// or a length other than 12, gives `None`.
pub fn parse_code(input: &str) -> Option<Code> {
    let chars = canonical(input)?;
    if chars.len() != ID_LEN + SECRET_LEN {
        return None;
    }
    let (id, secret) = chars.split_at(ID_LEN);
    Some(Code {
        id: id.to_owned(),
        secret: secret.to_owned(),
    })
}

/// `input` in upper case without whitespace and dashes, with O, I and L
/// read as digits; `None` for other characters outside the alphabet.
fn canonical(input: &str) -> Option<String> {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if c.is_whitespace() || c == '-' {
            continue;
        }
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        if !c.is_ascii() || !ALPHABET.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

/// A code the server waits for, as [`CodeStore`] keeps it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCode {
    pub id: String,
    pub secret: String,
    /// The account a client that pairs with this code is authorized for.
    pub account: String,
    /// What the user called the machine that will pair, if anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Unix seconds after which the code no longer works.
    pub expires: u64,
    pub attempts_left: u8,
}

impl PendingCode {
    /// The code as the user types it.
    pub fn code(&self) -> Code {
        Code {
            id: self.id.clone(),
            secret: self.secret.clone(),
        }
    }

    fn expired(&self, now: u64) -> bool {
        now >= self.expires
    }
}

impl fmt::Debug for PendingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingCode")
            .field("id", &self.id)
            .field("secret", &"<redacted>")
            .field("account", &self.account)
            .field("label", &self.label)
            .field("expires", &self.expires)
            .field("attempts_left", &self.attempts_left)
            .finish()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    codes: Vec<PendingCode>,
}

/// Serializes the read, change and write of every store in this process, so
/// two connections that fail at once both count.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// The codes a server waits for, in a JSON file written with mode 0600 and
/// replaced in one rename. A missing or unreadable file holds no codes.
/// Every method drops expired codes.
#[derive(Clone, Debug)]
pub struct CodeStore {
    path: PathBuf,
}

impl CodeStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Makes a code for `account` that works for `ttl` and
    /// [`DEFAULT_ATTEMPTS`] attempts. Its id differs from those of the other
    /// active codes.
    pub fn create(&self, account: &str, label: Option<&str>, ttl: Duration) -> io::Result<Code> {
        self.change(|codes, now| {
            let ids = ALPHABET.len().pow(ID_LEN as u32);
            if codes.len() >= ids {
                return Err(io::Error::other("too many pairing codes are active"));
            }
            let code = loop {
                let code = new_code()?;
                if !codes.iter().any(|entry| entry.id == code.id) {
                    break code;
                }
            };
            codes.push(PendingCode {
                id: code.id.clone(),
                secret: code.secret.clone(),
                account: account.to_owned(),
                label: label.map(str::to_owned),
                expires: now.saturating_add(ttl.as_secs()),
                attempts_left: DEFAULT_ATTEMPTS,
            });
            Ok((true, code))
        })
    }

    /// The codes that have not expired.
    pub fn active(&self) -> Vec<PendingCode> {
        self.read_only()
    }

    /// The active code with `id`.
    pub fn find(&self, id: &str) -> Option<PendingCode> {
        let id = canonical(id)?;
        self.read_only().into_iter().find(|entry| entry.id == id)
    }

    /// Takes one attempt of the code with `id` and returns it, or `None`
    /// when there is no such active code. The code is removed when this was
    /// its last attempt. A server calls this before it answers a client, and
    /// [`Self::consume`] after the exchange succeeded.
    pub fn attempt(&self, id: &str) -> io::Result<Option<PendingCode>> {
        let Some(id) = canonical(id) else {
            return Ok(None);
        };
        self.change(|codes, _| {
            let Some(index) = codes.iter().position(|entry| entry.id == id) else {
                return Ok((false, None));
            };
            let entry = codes[index].clone();
            take_attempt(codes, index);
            Ok((true, Some(entry)))
        })
    }

    /// Counts a failed attempt of the code with `id`, and removes the code
    /// when it has none left.
    pub fn failed(&self, id: &str) -> io::Result<()> {
        let Some(id) = canonical(id) else {
            return Ok(());
        };
        self.change(|codes, _| {
            let found = codes.iter().position(|entry| entry.id == id);
            if let Some(index) = found {
                take_attempt(codes, index);
            }
            Ok((found.is_some(), ()))
        })
    }

    /// Removes the code with `id` after it paired a machine.
    pub fn consume(&self, id: &str) -> io::Result<()> {
        self.remove(id)
    }

    /// Removes the code with `id` before anyone used it.
    pub fn revoke(&self, id: &str) -> io::Result<()> {
        self.remove(id)
    }

    fn remove(&self, id: &str) -> io::Result<()> {
        let Some(id) = canonical(id) else {
            return Ok(());
        };
        self.change(|codes, _| {
            let before = codes.len();
            codes.retain(|entry| entry.id != id);
            Ok((codes.len() != before, ()))
        })
    }

    /// The active codes. Writes the file back, as well as it can, when
    /// expired codes were dropped.
    fn read_only(&self) -> Vec<PendingCode> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let now = unix_now();
        let mut codes = self.load();
        let before = codes.len();
        codes.retain(|entry| !entry.expired(now));
        if codes.len() != before {
            let _ = self.save(&codes);
        }
        codes
    }

    /// Loads the active codes, lets `change` work on them, and writes them
    /// back when it says so or expired codes were dropped.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Vec<PendingCode>, u64) -> io::Result<(bool, T)>,
    ) -> io::Result<T> {
        let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let now = unix_now();
        let mut codes = self.load();
        let before = codes.len();
        codes.retain(|entry| !entry.expired(now));
        let (changed, value) = change(&mut codes, now)?;
        if changed || codes.len() != before {
            self.save(&codes)?;
        }
        Ok(value)
    }

    /// The file's codes; none when it is missing or corrupt.
    fn load(&self) -> Vec<PendingCode> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StoreFile>(&bytes).ok())
            .map(|file| file.codes)
            .unwrap_or_default()
    }

    fn save(&self, codes: &[PendingCode]) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            crate::create_private_dir(dir)?;
        }
        let file = StoreFile {
            codes: codes.to_vec(),
        };
        let text = Zeroizing::new(serde_json::to_vec_pretty(&file).map_err(io::Error::other)?);
        let partial = self.path.with_extension("partial");
        // A leftover from a crash may have another mode, which truncating
        // would keep.
        let _ = std::fs::remove_file(&partial);
        let mut out = crate::sys::mode(
            std::fs::OpenOptions::new().write(true).create_new(true),
            0o600,
        )
        .open(&partial)?;
        out.write_all(&text)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(partial, &self.path)
    }
}

fn take_attempt(codes: &mut Vec<PendingCode>, index: usize) {
    let entry = &mut codes[index];
    entry.attempts_left = entry.attempts_left.saturating_sub(1);
    if entry.attempts_left == 0 {
        codes.remove(index);
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The client's side of the exchange between [`client_start`] and
/// [`client_finish`].
pub struct ClientPake {
    spake: Spake2<Ed25519Group>,
    msg_a: Vec<u8>,
    client_fp: String,
    server_fp: String,
}

impl fmt::Debug for ClientPake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientPake").finish_non_exhaustive()
    }
}

/// The server's side of the exchange between [`server_respond`] and
/// [`server_finish`]: the confirmation it expects from the client.
pub struct ServerPake {
    client_confirm: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for ServerPake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerPake").finish_non_exhaustive()
    }
}

/// Starts the exchange on the client with the code's secret, the client's
/// own fingerprint and the fingerprint of the server it connected to.
/// Returns the state and the message for the server.
pub fn client_start(secret: &str, client_fp: &str, server_fp: &str) -> (ClientPake, Vec<u8>) {
    let (spake, msg_a) = Spake2::<Ed25519Group>::start_a(
        &Password::new(secret.as_bytes()),
        &Identity::new(client_fp.as_bytes()),
        &Identity::new(server_fp.as_bytes()),
    );
    let state = ClientPake {
        spake,
        msg_a: msg_a.clone(),
        client_fp: client_fp.to_owned(),
        server_fp: server_fp.to_owned(),
    };
    (state, msg_a)
}

/// Answers the client's message on the server, with the secret of the code
/// the client named, the client's fingerprint from the handshake and the
/// server's own. Returns the state, the message for the client and the
/// server's confirmation, which goes to the client with it.
pub fn server_respond(
    secret: &str,
    client_fp: &str,
    server_fp: &str,
    msg_a: &[u8],
) -> io::Result<(ServerPake, Vec<u8>, [u8; 32])> {
    let (spake, msg_b) = Spake2::<Ed25519Group>::start_b(
        &Password::new(secret.as_bytes()),
        &Identity::new(client_fp.as_bytes()),
        &Identity::new(server_fp.as_bytes()),
    );
    let key = Zeroizing::new(spake.finish(msg_a).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad pairing message: {error}"),
        )
    })?);
    let server_confirm = confirm(SERVER_LABEL, &key, msg_a, &msg_b, client_fp, server_fp);
    let client_confirm = Zeroizing::new(confirm(
        CLIENT_LABEL,
        &key,
        msg_a,
        &msg_b,
        client_fp,
        server_fp,
    ));
    Ok((ServerPake { client_confirm }, msg_b, server_confirm))
}

/// Checks the server's answer on the client and returns the client's
/// confirmation for the server. Fails when the server's confirmation does
/// not match: the code was wrong, or someone is in between.
pub fn client_finish(
    state: ClientPake,
    msg_b: &[u8],
    server_confirm: &[u8],
) -> io::Result<[u8; 32]> {
    let ClientPake {
        spake,
        msg_a,
        client_fp,
        server_fp,
    } = state;
    let key = Zeroizing::new(spake.finish(msg_b).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad pairing message: {error}"),
        )
    })?);
    let expected = Zeroizing::new(confirm(
        SERVER_LABEL,
        &key,
        &msg_a,
        msg_b,
        &client_fp,
        &server_fp,
    ));
    if !constant_time_eq(expected.as_slice(), server_confirm) {
        return Err(mismatch());
    }
    Ok(confirm(
        CLIENT_LABEL,
        &key,
        &msg_a,
        msg_b,
        &client_fp,
        &server_fp,
    ))
}

/// Checks the client's confirmation on the server. Success means the client
/// knows the code and used the same fingerprints.
pub fn server_finish(state: ServerPake, client_confirm: &[u8]) -> io::Result<()> {
    if constant_time_eq(state.client_confirm.as_slice(), client_confirm) {
        Ok(())
    } else {
        Err(mismatch())
    }
}

fn mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the pairing code does not match, or someone is in between",
    )
}

/// SHA3-256 over `label`, the SPAKE2 key and the transcript, each prefixed
/// with its length.
fn confirm(
    label: &[u8],
    key: &[u8],
    msg_a: &[u8],
    msg_b: &[u8],
    client_fp: &str,
    server_fp: &str,
) -> [u8; 32] {
    let mut hash = Sha3_256::new();
    for part in [
        label,
        key,
        msg_a,
        msg_b,
        client_fp.as_bytes(),
        server_fp.as_bytes(),
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&hash.finalize());
    out
}

/// Compares without stopping at the first difference. The length is not
/// secret.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: &str = "SHA3-256:client";
    const SERVER: &str = "SHA3-256:server";

    /// Runs the exchange with the given codes and fingerprints as each side
    /// sees them, and returns where it failed.
    fn exchange(
        client_secret: &str,
        server_secret: &str,
        client_sees: (&str, &str),
        server_sees: (&str, &str),
    ) -> Result<(), &'static str> {
        let (client, msg_a) = client_start(client_secret, client_sees.0, client_sees.1);
        let (server, msg_b, server_confirm) =
            server_respond(server_secret, server_sees.0, server_sees.1, &msg_a)
                .map_err(|_| "server_respond")?;
        let client_confirm =
            client_finish(client, &msg_b, &server_confirm).map_err(|_| "client_finish")?;
        server_finish(server, &client_confirm).map_err(|_| "server_finish")
    }

    #[test]
    fn the_right_code_pairs_both_sides() {
        let code = new_code().unwrap();
        let sides = (CLIENT, SERVER);
        assert_eq!(exchange(&code.secret, &code.secret, sides, sides), Ok(()));
    }

    #[test]
    fn a_wrong_code_fails_at_the_client() {
        let sides = (CLIENT, SERVER);
        assert_eq!(
            exchange("ABCDEFGHJK", "ABCDEFGHJM", sides, sides),
            Err("client_finish")
        );
    }

    /// A party in the middle shows the client its own key, so the client
    /// uses another server fingerprint than the server does.
    #[test]
    fn a_different_server_fingerprint_fails() {
        let secret = "ABCDEFGHJK";
        assert_eq!(
            exchange(
                secret,
                secret,
                (CLIENT, "SHA3-256:middle"),
                (CLIENT, SERVER)
            ),
            Err("client_finish")
        );
        assert_eq!(
            exchange(
                secret,
                secret,
                (CLIENT, SERVER),
                ("SHA3-256:middle", SERVER)
            ),
            Err("client_finish")
        );
    }

    #[test]
    fn tampered_messages_and_confirmations_fail() {
        let secret = "ABCDEFGHJK";
        let (client, msg_a) = client_start(secret, CLIENT, SERVER);
        let (_, mut msg_b, server_confirm) =
            server_respond(secret, CLIENT, SERVER, &msg_a).unwrap();
        let last = msg_b.len() - 1;
        msg_b[last] ^= 1;
        assert!(client_finish(client, &msg_b, &server_confirm).is_err());

        let (client, msg_a) = client_start(secret, CLIENT, SERVER);
        let (_, msg_b, mut server_confirm) =
            server_respond(secret, CLIENT, SERVER, &msg_a).unwrap();
        server_confirm[0] ^= 1;
        assert!(client_finish(client, &msg_b, &server_confirm).is_err());

        let (client, msg_a) = client_start(secret, CLIENT, SERVER);
        let (server, msg_b, server_confirm) =
            server_respond(secret, CLIENT, SERVER, &msg_a).unwrap();
        let mut client_confirm = client_finish(client, &msg_b, &server_confirm).unwrap();
        client_confirm[31] ^= 1;
        assert!(server_finish(server, &client_confirm).is_err());

        let (client, msg_a) = client_start(secret, CLIENT, SERVER);
        let (server, msg_b, server_confirm) =
            server_respond(secret, CLIENT, SERVER, &msg_a).unwrap();
        let client_confirm = client_finish(client, &msg_b, &server_confirm).unwrap();
        assert!(server_finish(server, &client_confirm[..31]).is_err());
    }

    /// The server cannot be made to take the client's role.
    #[test]
    fn a_message_from_the_wrong_side_is_refused() {
        let secret = "ABCDEFGHJK";
        let (_, msg_b, _) = {
            let (_, msg_a) = client_start(secret, CLIENT, SERVER);
            server_respond(secret, CLIENT, SERVER, &msg_a).unwrap()
        };
        assert!(server_respond(secret, CLIENT, SERVER, &msg_b).is_err());
        assert!(server_respond(secret, CLIENT, SERVER, b"short").is_err());
    }

    #[test]
    fn new_codes_use_the_alphabet_and_show_in_groups() {
        let code = new_code().unwrap();
        assert_eq!(code.id.len(), ID_LEN);
        assert_eq!(code.secret.len(), SECRET_LEN);
        assert!(
            code.id
                .bytes()
                .chain(code.secret.bytes())
                .all(|b| ALPHABET.contains(&b))
        );
        let shown = code.to_string();
        assert_eq!(shown.len(), 14);
        assert_eq!(parse_code(&shown), Some(code.clone()));
        assert!(!format!("{code:?}").contains(&code.secret));
        let code = Code {
            id: "AB".into(),
            secret: "CDEFGHJKMN".into(),
        };
        assert_eq!(code.to_string(), "AB-CDEFG-HJKMN");
    }

    #[test]
    fn parsing_normalizes_what_users_type() {
        let code = parse_code(" ab-cdefg hjkmn ").unwrap();
        assert_eq!(code.id, "AB");
        assert_eq!(code.secret, "CDEFGHJKMN");
        let code = parse_code("oi-lOIL0-00000").unwrap();
        assert_eq!(code.id, "01");
        assert_eq!(code.secret, "1011000000");
        assert_eq!(parse_code("ABCDEFGHJKMN"), parse_code("ab-cdefg-hjkmn"));
        assert_eq!(
            parse_code("AB-CDEFG-HJKMU"),
            None,
            "U is not in the alphabet"
        );
        assert_eq!(parse_code("AB-CDEFG-HJKM!"), None);
        assert_eq!(parse_code("AB-CDEFG-HJKM"), None, "too short");
        assert_eq!(parse_code("AB-CDEFG-HJKMNP"), None, "too long");
        assert_eq!(parse_code("AB-CDEFG-HJKMÄ"), None);
        assert_eq!(parse_code(""), None);
    }

    #[test]
    fn the_store_counts_attempts_and_consumes() {
        let dir = tempfile::tempdir().unwrap();
        let store = CodeStore::new(dir.path().join("remote").join("pairing.json"));
        let hour = Duration::from_secs(3600);
        let code = store.create("alice", Some("laptop"), hour).unwrap();
        let other = store.create("bob", None, hour).unwrap();
        assert_ne!(code.id, other.id);
        assert_eq!(store.active().len(), 2);

        let found = store.find(&code.id.to_lowercase()).unwrap();
        assert_eq!(found.code(), code);
        assert_eq!(found.account, "alice");
        assert_eq!(found.label.as_deref(), Some("laptop"));
        assert_eq!(found.attempts_left, DEFAULT_ATTEMPTS);

        for left in (1..DEFAULT_ATTEMPTS).rev() {
            store.failed(&code.id).unwrap();
            assert_eq!(store.find(&code.id).unwrap().attempts_left, left);
        }
        store.failed(&code.id).unwrap();
        assert!(store.find(&code.id).is_none(), "no attempts left");

        let taken = store.attempt(&other.id).unwrap().unwrap();
        assert_eq!(taken.attempts_left, DEFAULT_ATTEMPTS);
        assert_eq!(
            store.find(&other.id).unwrap().attempts_left,
            DEFAULT_ATTEMPTS - 1
        );
        store.consume(&other.id).unwrap();
        assert!(store.find(&other.id).is_none());
        assert!(store.attempt(&other.id).unwrap().is_none());

        let revoked = store.create("carol", None, hour).unwrap();
        store.revoke(&revoked.id).unwrap();
        assert!(store.active().is_empty());
        store.failed("ZZ").unwrap();
        store.consume("!!").unwrap();
    }

    #[test]
    fn the_last_attempt_still_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = CodeStore::new(dir.path().join("pairing.json"));
        let code = store
            .create("alice", None, Duration::from_secs(60))
            .unwrap();
        for _ in 0..DEFAULT_ATTEMPTS {
            assert!(store.attempt(&code.id).unwrap().is_some());
        }
        assert!(store.attempt(&code.id).unwrap().is_none());
    }

    #[test]
    fn expired_codes_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let store = CodeStore::new(dir.path().join("pairing.json"));
        let gone = store.create("alice", None, Duration::ZERO).unwrap();
        let kept = store
            .create("alice", None, Duration::from_secs(60))
            .unwrap();
        assert!(store.find(&gone.id).is_none());
        assert!(store.attempt(&gone.id).unwrap().is_none());
        let active = store.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, kept.id);
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains(&gone.secret), "the file drops it too");
    }

    #[test]
    fn a_missing_or_corrupt_file_holds_no_codes() {
        let dir = tempfile::tempdir().unwrap();
        let store = CodeStore::new(dir.path().join("pairing.json"));
        assert!(store.active().is_empty());
        assert!(store.find("AB").is_none());
        std::fs::write(store.path(), "{not json").unwrap();
        assert!(store.active().is_empty());
        let code = store
            .create("alice", None, Duration::from_secs(60))
            .unwrap();
        assert_eq!(store.find(&code.id).unwrap().account, "alice");
    }

    #[cfg(unix)]
    #[test]
    fn the_store_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let store = CodeStore::new(dir.path().join("pairing.json"));
        std::fs::write(store.path(), "{}").unwrap();
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        store
            .create("alice", None, Duration::from_secs(60))
            .unwrap();
        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
