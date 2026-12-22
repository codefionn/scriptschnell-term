//! The vault: secrets of clients' sandboxes, kept on this server.
//!
//! Three kinds of entry live here, each under the client key that made it
//! (its [`crate::keys::PublicKey::short_id`]), so no client sees another's:
//!
//! - project secrets, which a client sets for one of its projects and can
//!   replace or delete but never read back (see [`PROGRAM`]);
//! - tokens the sandbox proxy kept from coding agents' logins
//!   (`cmdterm_env::LoginToken`), with the fakes the sandboxes hold;
//! - the rules a client's extensions give its sandboxes on this server,
//!   with the real values of their secrets.
//!
//! Entries are kept in a redb database (`vault.redb` in the server's data
//! directory). Each value is sealed with XChaCha20-Poly1305 under the key in
//! `vault.key` beside the host key, bound to its own database key, so a copy
//! of the database alone, such as a snapshot of a Kubernetes volume, holds
//! no secret, and a value moved to another key does not open.
//!
//! A server can keep its vault on another server instead (`vault.remote`
//! in `server.json`). It reaches that server with its own host key, which
//! the other server's `authorized_keys` must list with the `storage`
//! option. There its entries live under its own key, apart from that
//! server's own entries and those of any other server that stores there.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use redb::{Database, TableDefinition};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::exec::{Channel, Outbox};
use crate::proto::Msg;

/// The program of the channel through which clients manage their project
/// secrets and servers use another server's vault.
pub const PROGRAM: &str = "cmdterm-remote:vault";

const ENTRIES: TableDefinition<&str, &[u8]> = TableDefinition::new("entries");

/// Longest value a client may store.
pub const MAX_VALUE: usize = 64 * 1024;
/// Longest input the channel takes.
const MAX_INPUT: usize = 1024 * 1024;
const REMOTE_TIMEOUT: Duration = Duration::from_secs(20);

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A project secret; the scope is the project's root.
    Secret,
    /// A token kept from an agent's login; the scope is the proxy's.
    Login,
    /// A client's extension rules; the scope is empty.
    Rules,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Login => "login",
            Self::Rules => "rules",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Secret, Self::Login, Self::Rules]
            .into_iter()
            .find(|kind| kind.name() == name)
    }
}

/// One entry, value and all.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub value: String,
    /// Hosts the value goes to, as in the sandbox's allowed hosts.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// The variable sandboxes get the fake in, for a project secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub var: Option<String>,
    /// The fake sandboxes hold for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fake: Option<String>,
    /// Seconds since 1970 of the last change.
    #[serde(default)]
    pub updated: u64,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("value", &"<hidden>")
            .field("hosts", &self.hosts)
            .field("var", &self.var)
            .field("fake", &self.fake)
            .field("updated", &self.updated)
            .finish()
    }
}

/// What a client learns about one of its entries: everything but the value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryInfo {
    pub name: String,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub var: Option<String>,
    #[serde(default)]
    pub updated: u64,
}

impl EntryInfo {
    fn of(name: &str, entry: &Entry) -> Self {
        Self {
            name: name.to_owned(),
            hosts: entry.hosts.clone(),
            var: entry.var.clone(),
            updated: entry.updated,
        }
    }
}

/// Seconds since 1970.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whether `name` may name an entry: 1 to 128 printable characters
/// without a NUL. Project secrets that name a variable follow its rules.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}

/// Whether `var` may name an environment variable.
pub fn valid_var(var: &str) -> bool {
    !var.is_empty()
        && var.len() <= 128
        && !var.starts_with(|c: char| c.is_ascii_digit())
        && var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Where the entries are.
pub enum Vault {
    Local(LocalVault),
    /// On another server, under this server's key there.
    Remote(RemoteVault),
}

impl Vault {
    /// The vault `server.json` asks for: on `remote` when set, else in
    /// `vault.redb` of the data directory, sealed with [`crate::Paths::vault_key`].
    pub fn open(paths: &crate::Paths, remote: Option<&str>) -> std::io::Result<Self> {
        match remote {
            Some(address) => Ok(Self::Remote(RemoteVault::new(paths.clone(), address))),
            None => LocalVault::open(&paths.data.join("vault.redb"), &paths.vault_key())
                .map(Self::Local),
        }
    }

    pub fn put(
        &self,
        owner: &str,
        kind: Kind,
        scope: &str,
        name: &str,
        entry: &Entry,
    ) -> Result<(), String> {
        match self {
            Self::Local(local) => local.put(owner, kind, scope, name, entry),
            Self::Remote(remote) => remote.put(owner, kind, scope, name, entry),
        }
    }

    pub fn get(
        &self,
        owner: &str,
        kind: Kind,
        scope: &str,
        name: &str,
    ) -> Result<Option<Entry>, String> {
        match self {
            Self::Local(local) => local.get(owner, kind, scope, name),
            Self::Remote(remote) => remote.get(owner, kind, scope, name),
        }
    }

    /// Every entry of `kind` in `scope`, or in every scope when `scope` is
    /// `None`, as (scope, name, entry).
    pub fn list(
        &self,
        owner: &str,
        kind: Kind,
        scope: Option<&str>,
    ) -> Result<Vec<(String, String, Entry)>, String> {
        match self {
            Self::Local(local) => local.list(owner, kind, scope),
            Self::Remote(remote) => remote.list(owner, kind, scope),
        }
    }

    /// True when there was such an entry.
    pub fn delete(&self, owner: &str, kind: Kind, scope: &str, name: &str) -> Result<bool, String> {
        match self {
            Self::Local(local) => local.delete(owner, kind, scope, name),
            Self::Remote(remote) => remote.delete(owner, kind, scope, name),
        }
    }
}

fn db_key(owner: &str, kind: Kind, scope: &str, name: &str) -> String {
    format!("{owner}\0{}\0{scope}\0{name}", kind.name())
}

fn check(owner: &str, scope: &str, name: &str) -> Result<(), String> {
    if owner.is_empty() || owner.contains('\0') || scope.contains('\0') || !valid_name(name) {
        return Err("bad vault entry name".into());
    }
    Ok(())
}

/// The vault in a database on this machine.
pub struct LocalVault {
    db: Database,
    cipher: XChaCha20Poly1305,
}

impl LocalVault {
    /// Opens or creates `database`. `key_file` holds the 32-byte key; a
    /// missing one is made, readable by this user alone.
    pub fn open(database: &Path, key_file: &Path) -> std::io::Result<Self> {
        let key = load_or_make_key(key_file)?;
        if let Some(dir) = database.parent() {
            crate::create_private_dir(dir)?;
        }
        let db = Database::create(database).map_err(std::io::Error::other)?;
        let txn = db.begin_write().map_err(std::io::Error::other)?;
        txn.open_table(ENTRIES).map_err(std::io::Error::other)?;
        txn.commit().map_err(std::io::Error::other)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(database, std::fs::Permissions::from_mode(0o600));
        }
        let cipher = XChaCha20Poly1305::new_from_slice(&key[..]).map_err(std::io::Error::other)?;
        Ok(Self { db, cipher })
    }

    fn seal(&self, key: &str, entry: &Entry) -> Result<Vec<u8>, String> {
        let plain = Zeroizing::new(serde_json::to_vec(entry).map_err(|e| e.to_string())?);
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let sealed = self
            .cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &plain,
                    aad: key.as_bytes(),
                },
            )
            .map_err(|_| "cannot seal the entry".to_owned())?;
        let mut out = Vec::with_capacity(1 + nonce.len() + sealed.len());
        out.push(1);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    fn open_value(&self, key: &str, sealed: &[u8]) -> Result<Entry, String> {
        let (version, rest) = sealed.split_first().ok_or("an empty entry")?;
        if *version != 1 || rest.len() < 24 {
            return Err("an entry in an unknown format".into());
        }
        let (nonce, data) = rest
            .split_first_chunk::<24>()
            .ok_or("an entry in an unknown format")?;
        let plain = Zeroizing::new(
            self.cipher
                .decrypt(
                    &XNonce::from(*nonce),
                    Payload {
                        msg: data,
                        aad: key.as_bytes(),
                    },
                )
                .map_err(|_| "an entry that does not open with this vault's key".to_owned())?,
        );
        serde_json::from_slice(&plain).map_err(|e| e.to_string())
    }

    pub fn put(
        &self,
        owner: &str,
        kind: Kind,
        scope: &str,
        name: &str,
        entry: &Entry,
    ) -> Result<(), String> {
        check(owner, scope, name)?;
        let key = db_key(owner, kind, scope, name);
        let sealed = self.seal(&key, entry)?;
        let txn = self.db.begin_write().map_err(|e| e.to_string())?;
        {
            let mut table = txn.open_table(ENTRIES).map_err(|e| e.to_string())?;
            table
                .insert(key.as_str(), sealed.as_slice())
                .map_err(|e| e.to_string())?;
        }
        txn.commit().map_err(|e| e.to_string())
    }

    pub fn get(
        &self,
        owner: &str,
        kind: Kind,
        scope: &str,
        name: &str,
    ) -> Result<Option<Entry>, String> {
        check(owner, scope, name)?;
        let key = db_key(owner, kind, scope, name);
        let txn = self.db.begin_read().map_err(|e| e.to_string())?;
        let table = txn.open_table(ENTRIES).map_err(|e| e.to_string())?;
        let Some(value) = table.get(key.as_str()).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        self.open_value(&key, value.value()).map(Some)
    }

    pub fn list(
        &self,
        owner: &str,
        kind: Kind,
        scope: Option<&str>,
    ) -> Result<Vec<(String, String, Entry)>, String> {
        check(owner, scope.unwrap_or(""), "-")?;
        let prefix = match scope {
            Some(scope) => format!("{owner}\0{}\0{scope}\0", kind.name()),
            None => format!("{owner}\0{}\0", kind.name()),
        };
        let txn = self.db.begin_read().map_err(|e| e.to_string())?;
        let table = txn.open_table(ENTRIES).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for item in table.range(prefix.as_str()..).map_err(|e| e.to_string())? {
            let (key, value) = item.map_err(|e| e.to_string())?;
            let key = key.value();
            let Some(rest) = key.strip_prefix(prefix.as_str()) else {
                break;
            };
            let (scope, name) = match scope {
                Some(scope) => (scope.to_owned(), rest.to_owned()),
                None => match rest.split_once('\0') {
                    Some((scope, name)) => (scope.to_owned(), name.to_owned()),
                    None => continue,
                },
            };
            out.push((scope, name, self.open_value(key, value.value())?));
        }
        Ok(out)
    }

    pub fn delete(&self, owner: &str, kind: Kind, scope: &str, name: &str) -> Result<bool, String> {
        check(owner, scope, name)?;
        let key = db_key(owner, kind, scope, name);
        let txn = self.db.begin_write().map_err(|e| e.to_string())?;
        let removed = {
            let mut table = txn.open_table(ENTRIES).map_err(|e| e.to_string())?;
            table
                .remove(key.as_str())
                .map_err(|e| e.to_string())?
                .is_some()
        };
        txn.commit().map_err(|e| e.to_string())?;
        Ok(removed)
    }
}

/// Reads the vault key, or makes one: 32 random bytes, hex in the file.
fn load_or_make_key(path: &Path) -> std::io::Result<Zeroizing<Vec<u8>>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let text = Zeroizing::new(text);
            let hex = text.trim();
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{}: not a vault key (64 hex digits)", path.display()),
                ));
            }
            let bytes = (0..32)
                .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap_or(0))
                .collect();
            Ok(Zeroizing::new(bytes))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut key = Zeroizing::new(vec![0u8; 32]);
            getrandom::fill(&mut key).map_err(std::io::Error::other)?;
            let hex = Zeroizing::new(key.iter().map(|b| format!("{b:02x}")).collect::<String>());
            if let Some(dir) = path.parent() {
                crate::create_private_dir(dir)?;
            }
            write_private(path, format!("{}\n", hex.as_str()).as_bytes())?;
            Ok(key)
        }
        Err(error) => Err(error),
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let partial = path.with_extension("partial");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = crate::sys::mode(&mut options, 0o600).open(&partial)?;
    file.write_all(data)?;
    file.sync_all()?;
    std::fs::rename(partial, path)
}

/// A vault on another server, reached through [`PROGRAM`] with this
/// server's key. Calls block for up to 20 seconds.
pub struct RemoteVault {
    paths: crate::Paths,
    address: String,
    /// One call at a time, so changes arrive in order.
    lock: Mutex<()>,
}

impl RemoteVault {
    pub fn new(paths: crate::Paths, address: &str) -> Self {
        Self {
            paths,
            address: cmdterm_env::RemoteTarget::new(address).address,
            lock: Mutex::new(()),
        }
    }

    fn call(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let out = crate::client::call(
            &self.paths,
            &self.address,
            PROGRAM,
            args,
            input.unwrap_or_default(),
            REMOTE_TIMEOUT,
        )
        .map_err(|error| format!("the vault server {}: {error}", self.address))?;
        if out.code != 0 {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "the vault server {}: {}",
                self.address,
                stderr.trim()
            ));
        }
        Ok(out.stdout)
    }

    pub fn put(
        &self,
        owner: &str,
        kind: Kind,
        scope: &str,
        name: &str,
        entry: &Entry,
    ) -> Result<(), String> {
        let input = serde_json::to_vec(entry).map_err(|e| e.to_string())?;
        self.call(
            &["store-put", owner, kind.name(), scope, name],
            Some(&input),
        )
        .map(drop)
    }

    pub fn get(
        &self,
        owner: &str,
        kind: Kind,
        scope: &str,
        name: &str,
    ) -> Result<Option<Entry>, String> {
        let out = self.call(&["store-get", owner, kind.name(), scope, name], None)?;
        serde_json::from_slice(&out).map_err(|e| e.to_string())
    }

    pub fn list(
        &self,
        owner: &str,
        kind: Kind,
        scope: Option<&str>,
    ) -> Result<Vec<(String, String, Entry)>, String> {
        let mut args = vec!["store-list", owner, kind.name()];
        if let Some(scope) = scope {
            args.push(scope);
        }
        let out = self.call(&args, None)?;
        serde_json::from_slice(&out).map_err(|e| e.to_string())
    }

    pub fn delete(&self, owner: &str, kind: Kind, scope: &str, name: &str) -> Result<bool, String> {
        let out = self.call(&["store-delete", owner, kind.name(), scope, name], None)?;
        Ok(out.starts_with(b"true"))
    }
}

/// Called after a client changed an entry: owner, kind, scope and name.
pub type OnChange = std::sync::Arc<dyn Fn(&str, Kind, &str, &str) + Send + Sync>;

/// Who opened a [`PROGRAM`] channel.
pub struct Caller {
    /// The key's short id: its own entries live under it.
    pub owner: String,
    /// The key has the `storage` option: it may keep entries of its own
    /// under `via:<owner>/` and read them back.
    pub storage: bool,
}

/// Answers a [`PROGRAM`] open once its input is in. Clients may list,
/// set and delete their project secrets and list and delete their login
/// tokens; only servers with the `storage` option read values, and only
/// those they stored.
///
/// - `list KIND SCOPE`: a JSON array of [`EntryInfo`].
/// - `set secret SCOPE NAME`, input a JSON [`Entry`] (`value`, `hosts`,
///   `var`).
/// - `delete KIND SCOPE NAME`: prints `true` or `false`.
/// - `store-put|store-get|store-list|store-delete NS KIND SCOPE [NAME]`.
pub fn open(
    id: u32,
    args: Vec<String>,
    caller: Caller,
    vault: std::sync::Arc<Vault>,
    on_change: OnChange,
    out: Outbox,
) -> Box<dyn Channel> {
    Box::new(VaultChannel {
        id,
        args,
        caller,
        vault,
        on_change,
        input: Vec::new(),
        out: Some(out),
    })
}

struct VaultChannel {
    id: u32,
    args: Vec<String>,
    caller: Caller,
    vault: std::sync::Arc<Vault>,
    on_change: OnChange,
    input: Vec<u8>,
    out: Option<Outbox>,
}

impl Channel for VaultChannel {
    fn input(&mut self, data: Vec<u8>) {
        if self.input.len() + data.len() <= MAX_INPUT {
            self.input.extend_from_slice(&data);
        } else {
            self.input = vec![0];
        }
    }

    fn close_input(&mut self) {
        let Some(out) = self.out.take() else {
            return;
        };
        let (code, text) = match self.answer() {
            Ok(text) => (0, text),
            Err(error) => (1, format!("{error}\n")),
        };
        let msg = if code == 0 {
            Msg::Data(self.id, text.into_bytes())
        } else {
            Msg::Stderr(self.id, text.into_bytes())
        };
        let _ = out.send(msg);
        let _ = out.send(Msg::Exit(self.id, code));
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        self.out = None;
    }
}

impl VaultChannel {
    fn answer(&self) -> Result<String, String> {
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        let owner = self.caller.owner.as_str();
        let kind =
            |name: &str| Kind::from_name(name).ok_or_else(|| format!("no entry kind {name}"));
        match args.as_slice() {
            ["list", k, scope] => {
                let kind = kind(k)?;
                if kind == Kind::Rules {
                    return Err("rules are not listed".into());
                }
                let entries = self.vault.list(owner, kind, Some(scope))?;
                let infos: Vec<EntryInfo> = entries
                    .iter()
                    .map(|(_, name, entry)| EntryInfo::of(name, entry))
                    .collect();
                serde_json::to_string(&infos).map_err(|e| e.to_string())
            }
            ["set", "secret", scope, name] => {
                let mut entry: Entry = serde_json::from_slice(&self.input)
                    .map_err(|e| format!("the input is not a secret: {e}"))?;
                if entry.value.is_empty() || entry.value.len() > MAX_VALUE {
                    return Err("a secret's value must hold 1 byte to 64 KiB".into());
                }
                if entry.var.as_deref().is_some_and(|var| !valid_var(var)) {
                    return Err("not a variable name".into());
                }
                if entry
                    .hosts
                    .iter()
                    .any(|h| h.is_empty() || h == "*" || !cmdterm_env::valid_host_pattern(h))
                {
                    return Err("a secret's hosts must be host names or *.domain patterns".into());
                }
                // A new value keeps the fake sandboxes already hold.
                let old = self.vault.get(owner, Kind::Secret, scope, name)?;
                entry.fake = old.and_then(|old| old.fake);
                entry.updated = now();
                self.vault.put(owner, Kind::Secret, scope, name, &entry)?;
                (self.on_change)(owner, Kind::Secret, scope, name);
                Ok(String::new())
            }
            ["delete", k, scope, name] => {
                let kind = kind(k)?;
                if kind == Kind::Rules {
                    return Err("rules are replaced, not deleted".into());
                }
                let removed = self.vault.delete(owner, kind, scope, name)?;
                (self.on_change)(owner, kind, scope, name);
                Ok(format!("{removed}\n"))
            }
            [op, ns, k, rest @ ..] if op.starts_with("store-") => {
                if !self.caller.storage {
                    return Err("this key may not keep entries here (no storage option)".into());
                }
                if ns.is_empty() || ns.contains('\0') {
                    return Err("bad namespace".into());
                }
                let owner = format!("via:{owner}/{ns}");
                let kind = kind(k)?;
                match (*op, rest) {
                    ("store-put", [scope, name]) => {
                        let entry: Entry = serde_json::from_slice(&self.input)
                            .map_err(|e| format!("the input is not an entry: {e}"))?;
                        self.vault.put(&owner, kind, scope, name, &entry)?;
                        Ok(String::new())
                    }
                    ("store-get", [scope, name]) => {
                        let entry = self.vault.get(&owner, kind, scope, name)?;
                        serde_json::to_string(&entry).map_err(|e| e.to_string())
                    }
                    ("store-list", [scope]) => {
                        let entries = self.vault.list(&owner, kind, Some(scope))?;
                        serde_json::to_string(&entries).map_err(|e| e.to_string())
                    }
                    ("store-list", []) => {
                        let entries = self.vault.list(&owner, kind, None)?;
                        serde_json::to_string(&entries).map_err(|e| e.to_string())
                    }
                    ("store-delete", [scope, name]) => {
                        let removed = self.vault.delete(&owner, kind, scope, name)?;
                        Ok(format!("{removed}\n"))
                    }
                    _ => Err("bad storage request".into()),
                }
            }
            _ => Err(
                "usage: list KIND SCOPE | set secret SCOPE NAME | delete KIND SCOPE NAME".into(),
            ),
        }
    }
}

/// The client side of [`PROGRAM`] for project secrets.
pub mod client {
    use super::{Entry, EntryInfo, PROGRAM};
    use cmdterm_env::Environment;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(20);

    fn run(env: &Environment, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let command = env.command(PROGRAM).args(args.iter().copied());
        let output = match input {
            Some(input) => command
                .stdout_with_input(input)
                .map_err(|e| e.to_string())?,
            None => {
                let out = command.output_within(TIMEOUT).map_err(|e| e.to_string())?;
                if !out.status.success() {
                    return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
                }
                out.stdout
            }
        };
        Ok(output)
    }

    /// The project secrets of `project` (its root on the server).
    pub fn list_secrets(env: &Environment, project: &str) -> Result<Vec<EntryInfo>, String> {
        let out = run(env, &["list", "secret", project], None)?;
        serde_json::from_slice(&out).map_err(|e| e.to_string())
    }

    /// Sets or replaces a project secret.
    pub fn set_secret(
        env: &Environment,
        project: &str,
        name: &str,
        value: &str,
        hosts: &[String],
        var: Option<&str>,
    ) -> Result<(), String> {
        let entry = Entry {
            value: value.to_owned(),
            hosts: hosts.to_vec(),
            var: var.map(str::to_owned),
            ..Entry::default()
        };
        let input = zeroize::Zeroizing::new(serde_json::to_vec(&entry).map_err(|e| e.to_string())?);
        run(env, &["set", "secret", project, name], Some(&input)).map(drop)
    }

    pub fn delete_secret(env: &Environment, project: &str, name: &str) -> Result<(), String> {
        run(env, &["delete", "secret", project, name], None).map(drop)
    }

    /// The agents' logins the server keeps for sandboxes of `scope`.
    pub fn list_logins(env: &Environment, scope: &str) -> Result<Vec<EntryInfo>, String> {
        let out = run(env, &["list", "login", scope], None)?;
        serde_json::from_slice(&out).map_err(|e| e.to_string())
    }

    pub fn delete_login(env: &Environment, scope: &str, name: &str) -> Result<(), String> {
        run(env, &["delete", "login", scope, name], None).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(value: &str) -> Entry {
        Entry {
            value: value.into(),
            hosts: vec!["api.example".into()],
            ..Entry::default()
        }
    }

    #[test]
    fn entries_stay_with_their_owner_and_open_only_with_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("data/vault.redb");
        let key = dir.path().join("keys/vault.key");
        let vault = LocalVault::open(&db, &key).unwrap();
        vault
            .put(
                "alice",
                Kind::Secret,
                "/srv/app",
                "NPM_TOKEN",
                &entry("npm_secret"),
            )
            .unwrap();
        vault
            .put("bob", Kind::Secret, "/srv/app", "NPM_TOKEN", &entry("bobs"))
            .unwrap();
        vault
            .put("alice", Kind::Secret, "/srv/other", "X", &entry("x"))
            .unwrap();
        assert_eq!(
            vault
                .get("alice", Kind::Secret, "/srv/app", "NPM_TOKEN")
                .unwrap()
                .unwrap()
                .value,
            "npm_secret"
        );
        let mine = vault.list("alice", Kind::Secret, Some("/srv/app")).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(vault.list("alice", Kind::Secret, None).unwrap().len(), 2);
        assert!(vault.list("alice", Kind::Login, None).unwrap().is_empty());
        // The database holds no value in the clear.
        drop(vault);
        let raw = std::fs::read(&db).unwrap();
        assert!(!raw.windows(10).any(|w| w == b"npm_secret"));
        // Another key opens nothing.
        let other = dir.path().join("keys/other.key");
        let wrong = LocalVault::open(&db, &other).unwrap();
        assert!(
            wrong
                .get("alice", Kind::Secret, "/srv/app", "NPM_TOKEN")
                .is_err()
        );
        drop(wrong);
        let vault = LocalVault::open(&db, &key).unwrap();
        assert!(
            vault
                .delete("alice", Kind::Secret, "/srv/app", "NPM_TOKEN")
                .unwrap()
        );
        assert!(
            !vault
                .delete("alice", Kind::Secret, "/srv/app", "NPM_TOKEN")
                .unwrap()
        );
        assert!(
            vault
                .get("bob", Kind::Secret, "/srv/app", "NPM_TOKEN")
                .unwrap()
                .is_some()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&key).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    fn ask(
        vault: &std::sync::Arc<Vault>,
        caller: Caller,
        args: &[&str],
        input: &[u8],
    ) -> (i32, String) {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let mut channel = open(
            1,
            args.iter().map(|a| (*a).to_owned()).collect(),
            caller,
            std::sync::Arc::clone(vault),
            std::sync::Arc::new(|_: &str, _: Kind, _: &str, _: &str| {}),
            tx,
        );
        channel.input(input.to_vec());
        channel.close_input();
        let mut text = String::new();
        loop {
            match rx.recv().unwrap() {
                Msg::Data(_, data) | Msg::Stderr(_, data) => {
                    text.push_str(&String::from_utf8_lossy(&data))
                }
                Msg::Exit(_, code) => return (code, text),
                _ => {}
            }
        }
    }

    fn user(owner: &str) -> Caller {
        Caller {
            owner: owner.into(),
            storage: false,
        }
    }

    #[test]
    fn clients_set_and_list_secrets_but_never_read_them() {
        let dir = tempfile::tempdir().unwrap();
        let vault = std::sync::Arc::new(Vault::Local(
            LocalVault::open(&dir.path().join("v.redb"), &dir.path().join("v.key")).unwrap(),
        ));
        let set = br#"{"value":"sk-live-123","hosts":["api.example"],"var":"API_KEY"}"#;
        assert_eq!(
            ask(&vault, user("a"), &["set", "secret", "/p", "api"], set).0,
            0
        );
        let (code, listed) = ask(&vault, user("a"), &["list", "secret", "/p"], b"");
        assert_eq!(code, 0);
        assert!(
            listed.contains("\"api\"") && listed.contains("API_KEY"),
            "{listed}"
        );
        assert!(!listed.contains("sk-live"), "{listed}");
        assert_eq!(
            ask(&vault, user("b"), &["list", "secret", "/p"], b"").1,
            "[]"
        );
        // Reading values takes the storage option, and then only what the
        // key stored itself.
        assert_eq!(
            ask(
                &vault,
                user("a"),
                &["store-get", "x", "secret", "/p", "api"],
                b""
            )
            .0,
            1
        );
        let server = || Caller {
            owner: "srv".into(),
            storage: true,
        };
        let put = br#"{"value":"kept"}"#;
        assert_eq!(
            ask(
                &vault,
                server(),
                &["store-put", "u1", "login", "s", "n"],
                put
            )
            .0,
            0
        );
        let (code, got) = ask(
            &vault,
            server(),
            &["store-get", "u1", "login", "s", "n"],
            b"",
        );
        assert_eq!(code, 0);
        assert!(got.contains("kept"));
        // Another storing server, or a client, sees none of it.
        let other = Caller {
            owner: "srv2".into(),
            storage: true,
        };
        assert_eq!(
            ask(&vault, other, &["store-get", "u1", "login", "s", "n"], b"").1,
            "null"
        );
        assert_eq!(
            ask(&vault, user("srv"), &["list", "login", "s"], b"").1,
            "[]"
        );
        let bad = br#"{"value":"v","hosts":["*"]}"#;
        assert_eq!(
            ask(&vault, user("a"), &["set", "secret", "/p", "x"], bad).0,
            1
        );
    }
}
