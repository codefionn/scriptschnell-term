//! Accounts: which person a key belongs to on this server.
//!
//! A desktop that serves from the app belongs to one person, so it has one
//! account, the owner's, and every machine paired with it joins that
//! account. A dedicated server (`scriptschnell-term-remote serve`) is made for
//! several people: each has an account, found by a single sign-on login
//! (issuer and subject) or created by a pairing code an administrator made
//! with `scriptschnell-term-remote invite`, and every device that logs in to
//! it adds its key.
//!
//! The keys of one account share what the server keeps for them: sessions,
//! vault entries, sandboxes and the project list ([`crate::projects`]), so
//! a second laptop that logs in as the same person sees the same projects
//! and can attach to the same terminals.
//!
//! `accounts.json` lives in `remote/` of the configuration directory, mode
//! 0600, beside `known_hosts`. Unlike `authorized_keys` it is written by the
//! server itself, so it never lives in a read-only `--server-dir`.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

use crate::keys::{KeyOptions, PublicKey};

/// The id of the owner's account on a desktop that serves from the app.
pub const OWNER: &str = "owner";

/// One person on this server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    /// What sessions, vault entries and projects are kept under. Path-safe:
    /// letters, digits, `-` and `_`.
    pub id: String,
    /// The name people see: the login's name or email, or what the
    /// administrator typed.
    pub name: String,
    /// Single sign-on identities that log in to this account.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub logins: Vec<Login>,
    /// The devices of this person.
    pub devices: Vec<Device>,
    /// Whether the account's keys run commands on this machine itself.
    /// `None` follows `offer_host` in `server.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<bool>,
}

/// A single sign-on identity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub issuer: String,
    pub subject: String,
}

/// One device's key in an account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Device {
    /// The key line, as `authorized_keys` holds it.
    pub key: String,
    /// The name the device gave itself when it joined.
    pub name: String,
    /// Unix seconds when it joined.
    pub added: u64,
}

impl Device {
    pub fn public_key(&self) -> Option<PublicKey> {
        PublicKey::parse(&self.key)
    }
}

/// `accounts.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Accounts {
    pub accounts: Vec<Account>,
}

impl Accounts {
    /// Reads `path`. A missing file has no accounts; a file that does not
    /// parse is an error, so a damaged file never drops every account
    /// silently on the next write.
    pub fn load(path: &Path) -> io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {e}", path.display()),
                )
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes `path` with mode 0600, through a temporary file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_private(
            path,
            &serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
        )
    }

    /// The account that `key` is a device of.
    pub fn of_key(&self, key: &PublicKey) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|account| (account.devices.iter()).any(|d| d.public_key().as_ref() == Some(key)))
    }

    pub fn get(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Account> {
        self.accounts.iter_mut().find(|a| a.id == id)
    }

    /// The account of a single sign-on identity.
    pub fn of_login(&self, issuer: &str, subject: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| {
            (account.logins.iter()).any(|l| l.issuer == issuer && l.subject == subject)
        })
    }

    /// Makes the account `id` named `name` unless it exists. Returns its id.
    pub fn ensure(&mut self, id: &str, name: &str) -> String {
        if self.get(id).is_none() {
            self.accounts.push(Account {
                id: id.to_owned(),
                name: name.to_owned(),
                ..Account::default()
            });
        }
        id.to_owned()
    }

    /// Makes the account of a single sign-on identity unless it exists.
    pub fn ensure_login(&mut self, issuer: &str, subject: &str, name: &str) -> String {
        if let Some(account) = self.of_login(issuer, subject) {
            return account.id.clone();
        }
        let id = login_id(issuer, subject);
        self.ensure(&id, name);
        if let Some(account) = self.get_mut(&id) {
            account.logins.push(Login {
                issuer: issuer.to_owned(),
                subject: subject.to_owned(),
            });
        }
        id
    }

    /// Adds `key` as the device `name` to the account `id`, taking it out
    /// of any other account first: a key is one person's. False when there
    /// is no such account.
    pub fn add_device(&mut self, id: &str, key: &PublicKey, name: &str) -> bool {
        if self.get(id).is_none() {
            return false;
        }
        self.remove_device(key);
        let name = clean_name(name);
        if let Some(account) = self.get_mut(id) {
            account.devices.push(Device {
                key: key.to_line(&name),
                name,
                added: now(),
            });
        }
        true
    }

    /// Takes `key` out of its account. Returns whether it was in one.
    pub fn remove_device(&mut self, key: &PublicKey) -> bool {
        let mut removed = false;
        for account in &mut self.accounts {
            let before = account.devices.len();
            account
                .devices
                .retain(|d| d.public_key().as_ref() != Some(key));
            removed |= account.devices.len() != before;
        }
        removed
    }

    /// Removes the account `id` with its devices. Its sessions and vault
    /// entries stay until they end or are deleted.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.accounts.len();
        self.accounts.retain(|a| a.id != id);
        self.accounts.len() != before
    }

    /// The options a device of `account` logs in with. The owner of a
    /// desktop gets everything; others follow `server.json` unless the
    /// account says otherwise.
    pub fn options(account: &Account) -> KeyOptions {
        if account.id == OWNER {
            return KeyOptions {
                host: Some(true),
                projects: Some(true),
                ..KeyOptions::default()
            };
        }
        KeyOptions {
            host: account.host,
            projects: Some(true),
            ..KeyOptions::default()
        }
    }
}

/// The account id of a single sign-on identity: stable, path-safe, and
/// revealing neither the issuer nor the subject.
pub fn login_id(issuer: &str, subject: &str) -> String {
    let digest = Sha3_256::digest(format!("{issuer}\0{subject}").as_bytes());
    let hex: String = digest[..10].iter().map(|b| format!("{b:02x}")).collect();
    format!("sso-{hex}")
}

/// A path-safe account id from a name an administrator typed.
pub fn id_from_name(name: &str) -> Option<String> {
    let id: String = (name.trim().chars())
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let id = id.trim_matches('-').to_owned();
    (!id.is_empty() && id.len() <= 64 && id != OWNER).then_some(id)
}

/// A device or account name as received from the network: one line, no
/// control characters, at most 64 characters.
pub fn clean_name(name: &str) -> String {
    crate::sanitize_terminal_text(name)
        .trim()
        .chars()
        .take(64)
        .collect()
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes `bytes` to `path` with mode 0600 through a temporary file in
/// the same directory, so readers never see half a file.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        crate::create_private_dir(dir)?;
    }
    let mut temporary = PathBuf::from(path);
    temporary
        .as_mut_os_string()
        .push(format!(".{}.tmp", std::process::id()));
    {
        let mut file = crate::sys::mode(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
            0o600,
        )
        .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Identity;

    #[test]
    fn a_key_belongs_to_one_account() {
        let key = Identity::generate().unwrap().public().clone();
        let mut accounts = Accounts::default();
        accounts.ensure("anna", "Anna");
        accounts.ensure("ben", "Ben");
        assert!(accounts.add_device("anna", &key, "laptop"));
        assert_eq!(accounts.of_key(&key).unwrap().id, "anna");
        assert!(accounts.add_device("ben", &key, "laptop"));
        assert_eq!(accounts.of_key(&key).unwrap().id, "ben");
        assert!(accounts.get("anna").unwrap().devices.is_empty());
        assert!(!accounts.add_device("nobody", &key, "x"));
    }

    #[test]
    fn logins_find_their_account_again() {
        let mut accounts = Accounts::default();
        let id = accounts.ensure_login("https://idp", "42", "anna@example.com");
        assert!(id.starts_with("sso-"));
        assert_eq!(accounts.ensure_login("https://idp", "42", "other"), id);
        assert_eq!(accounts.accounts.len(), 1);
        assert_ne!(accounts.ensure_login("https://idp", "43", "x"), id);
    }

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote").join("accounts.json");
        let key = Identity::generate().unwrap().public().clone();
        let mut accounts = Accounts::default();
        accounts.ensure(OWNER, "Me");
        accounts.add_device(OWNER, &key, "desk\u{1b}[31mtop");
        accounts.save(&path).unwrap();
        let loaded = Accounts::load(&path).unwrap();
        assert_eq!(loaded, accounts);
        assert_eq!(loaded.accounts[0].devices[0].name, "desk[31mtop");
        assert!(
            Accounts::load(&dir.path().join("missing"))
                .unwrap()
                .accounts
                .is_empty()
        );
        std::fs::write(&path, "{not json").unwrap();
        assert!(Accounts::load(&path).is_err());
    }

    #[test]
    fn ids_from_names_are_path_safe() {
        assert_eq!(id_from_name(" Anna Smith ").as_deref(), Some("anna-smith"));
        assert_eq!(id_from_name("../x").as_deref(), Some("x"));
        assert_eq!(id_from_name("owner"), None);
        assert_eq!(id_from_name("  "), None);
    }
}
