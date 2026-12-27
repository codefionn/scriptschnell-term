//! The machines this one knows by name: `remote/machines.json`.
//!
//! Every machine is one entry, found by its key, whatever address reaches
//! it: a desktop has its LAN address at home and its VPN address on the
//! road, and both lead to the same entry. A location names the machine
//! (`cmdterm://desktop/~/src`), and [`crate::client::connect`] tries its
//! addresses in order and accepts only its key there.
//!
//! Two kinds of machine are kept. A desktop runs the app and belongs to one
//! person; pairing makes it this person's and trust goes both ways. A
//! server is for several people; this machine logs in to an account there
//! ([`crate::accounts`]).
//!
//! The file also names the person (`owner`) and this machine (`name`),
//! which pairing tells the other side.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::DEFAULT_PORT;
use crate::keys::PublicKey;

/// What kind of machine an entry is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The app on another computer of the same person.
    #[default]
    Desktop,
    /// A server for several people, where this machine has an account.
    Server,
    /// A host reached over SSH. Its one address is the SSH destination,
    /// `[user@]host[:port]`, and it has no key here: SSH checks its own.
    Ssh,
}

/// One known machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    /// What locations and the sidebar call it: letters, digits, `-`,
    /// `_` and `.`, unique in the book.
    pub name: String,
    pub kind: Kind,
    /// Its key line. Empty for an SSH host.
    pub key: String,
    /// Where it answers, `host:port`, tried in this order.
    pub addresses: Vec<String>,
    /// The account this machine logged in to there, on a server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Show its projects in the sidebar.
    #[serde(default = "yes")]
    pub projects: bool,
    /// Unix seconds when it was paired. The newer of this and a removal
    /// ([`Removed`]) counts when desktops compare their books.
    pub added: u64,
}

/// A desktop the person removed. Desktops tell each other, so one that is
/// lost is locked out everywhere and syncing does not bring it back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Removed {
    /// Its key line.
    pub key: String,
    /// Unix seconds when it was removed.
    pub at: u64,
}

fn yes() -> bool {
    true
}

impl Machine {
    pub fn public_key(&self) -> Option<PublicKey> {
        PublicKey::parse(&self.key)
    }

    /// The location of its home folder: `cmdterm://name/~/`, or for an SSH
    /// host what [`ssh_prefix`] starts with.
    pub fn home(&self) -> String {
        match self.kind {
            Kind::Ssh => format!(
                "{}~/",
                ssh_prefix(
                    self.addresses
                        .first()
                        .map_or(self.name.as_str(), String::as_str)
                )
            ),
            _ => format!("cmdterm://{}/~/", self.name),
        }
    }
}

/// `machines.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    /// The person's name, shown to machines they pair.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// This machine's name, as others list it. Empty uses the host name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub machines: Vec<Machine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<Removed>,
    /// Whether the app took over the machines known before the book.
    pub migrated: bool,
}

impl Book {
    /// Reads `path`; a missing or damaged file is an empty book.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        crate::accounts::write_private(path, &bytes)
    }

    /// This machine's name: the one set, else the host name.
    pub fn this_name(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        host_name()
    }

    pub fn by_name(&self, name: &str) -> Option<&Machine> {
        self.machines
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(name))
    }

    /// The machine `name` when the app's own protocol reaches it, not SSH.
    fn remote_by_name(&self, name: &str) -> Option<&Machine> {
        self.by_name(name).filter(|m| m.kind != Kind::Ssh)
    }

    pub fn by_key(&self, key: &PublicKey) -> Option<&Machine> {
        self.machines
            .iter()
            .find(|m| m.public_key().as_ref() == Some(key))
    }

    /// The machine an address of a location means: one named like its
    /// host, on the default port or its own, or one that lists the address.
    pub fn resolve(&self, address: &str) -> Option<&Machine> {
        let (host, port) = split_port(address);
        if port.is_none_or(|p| p == DEFAULT_PORT)
            && let Some(machine) = self.remote_by_name(host)
        {
            return Some(machine);
        }
        let full = with_port(address);
        (self.machines.iter())
            .filter(|m| m.kind != Kind::Ssh)
            .find(|m| m.addresses.iter().any(|a| with_port(a) == full))
    }

    /// The addresses to try for `address`: the machine's when it names
    /// one, with `address` itself first unless it is the machine's name.
    pub fn candidates(&self, address: &str) -> Vec<String> {
        let Some(machine) = self.resolve(address) else {
            return vec![address.to_owned()];
        };
        let mut list = Vec::new();
        if machine.has_address(address) {
            list.push(with_port(address));
        }
        for candidate in &machine.addresses {
            let candidate = with_port(candidate);
            if !list.contains(&candidate) {
                list.push(candidate);
            }
        }
        list
    }

    /// Adds `machine`, or merges it into the entry with the same key: the
    /// new addresses go first, and the old ones stay after them. A name
    /// another machine has gets a number. Returns the name it got.
    pub fn upsert(&mut self, mut machine: Machine) -> String {
        machine.name = clean_name(&machine.name);
        let key = machine.public_key();
        if let Some(existing) =
            (self.machines.iter_mut()).find(|m| key.is_some() && m.public_key() == key)
        {
            for address in std::mem::take(&mut existing.addresses) {
                if !machine.addresses.contains(&address) {
                    machine.addresses.push(address);
                }
            }
            existing.addresses = machine.addresses;
            existing.kind = machine.kind;
            existing.added = existing.added.max(machine.added);
            existing.projects |= machine.projects;
            if machine.account.is_some() {
                existing.account = machine.account;
            }
            return existing.name.clone();
        }
        let base = if machine.name.is_empty() {
            "machine".to_owned()
        } else {
            machine.name.clone()
        };
        let mut name = base.clone();
        let mut n = 2;
        while self.by_name(&name).is_some() {
            name = format!("{base}-{n}");
            n += 1;
        }
        machine.name = name.clone();
        self.machines.push(machine);
        name
    }

    /// Renames the machine `from` to `to`. Fails when `to` is not a valid
    /// name or another machine has it.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = clean_name(to);
        if to.is_empty() {
            return Err("a name needs letters or digits".into());
        }
        if !to.eq_ignore_ascii_case(from) && self.by_name(&to).is_some() {
            return Err(format!("another machine is called {to}"));
        }
        let Some(machine) = self
            .machines
            .iter_mut()
            .find(|m| m.name.eq_ignore_ascii_case(from))
        else {
            return Err(format!("no machine is called {from}"));
        };
        machine.name = to;
        Ok(())
    }

    /// When the machine with `key` was removed last.
    pub fn removed_at(&self, key: &PublicKey) -> Option<u64> {
        (self.removed.iter())
            .filter(|r| PublicKey::parse(&r.key).as_ref() == Some(key))
            .map(|r| r.at)
            .max()
    }

    /// Notes that the machine with `key` was removed at `at`.
    pub fn note_removed(&mut self, key: &PublicKey, at: u64) {
        let at = self.removed_at(key).map_or(at, |known| known.max(at));
        (self.removed).retain(|r| PublicKey::parse(&r.key).as_ref() != Some(key));
        self.removed.push(Removed {
            key: key.to_line(""),
            at,
        });
    }

    /// Removes the machine `name` and, for a desktop, notes its key as
    /// removed. Returns it.
    pub fn forget(&mut self, name: &str) -> Option<Machine> {
        let machine = self.remove(name)?;
        if machine.kind == Kind::Desktop
            && let Some(key) = machine.public_key()
        {
            self.note_removed(&key, crate::accounts::now().max(machine.added + 1));
        }
        Some(machine)
    }

    /// Removes the machine `name`. Returns it.
    pub fn remove(&mut self, name: &str) -> Option<Machine> {
        let index = self
            .machines
            .iter()
            .position(|m| m.name.eq_ignore_ascii_case(name))?;
        Some(self.machines.remove(index))
    }
}

impl Machine {
    /// Whether `address` is one of its addresses.
    pub fn has_address(&self, address: &str) -> bool {
        let full = with_port(address);
        self.addresses.iter().any(|a| with_port(a) == full)
    }
}

/// A machine name made from what someone typed or another machine sent:
/// lower case, letters, digits, `-`, `_` and `.`, at most 63 characters.
pub fn clean_name(name: &str) -> String {
    let name: String = (name.trim().chars())
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    name.trim_matches(|c| c == '-' || c == '.').to_owned()
}

/// What a location on the SSH host `destination` starts with, before its
/// path: `[user@]host:`, or `ssh://[user@]host:port/` with a port.
pub fn ssh_prefix(destination: &str) -> String {
    match split_port(destination) {
        (host, Some(port)) => format!("ssh://{host}:{port}/"),
        (_, None) => format!("{destination}:"),
    }
}

/// `host` and the port of `host:port`, `[v6]:port` or a bare host.
fn split_port(address: &str) -> (&str, Option<u16>) {
    if let Some((host, port)) = address.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
        && (!host.contains(':') || host.ends_with(']'))
    {
        return (host, Some(port));
    }
    (address, None)
}

/// `address` with the default port when it has none.
pub fn with_port(address: &str) -> String {
    match split_port(address) {
        (_, Some(_)) => address.to_owned(),
        (host, None) => format!("{host}:{DEFAULT_PORT}"),
    }
}

/// This machine's host name, made a machine name.
pub fn host_name() -> String {
    let name = std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    let name = clean_name(name.split('.').next().unwrap_or(""));
    if name.is_empty() {
        "this-machine".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Identity;

    fn machine(name: &str, key: &PublicKey, addresses: &[&str]) -> Machine {
        Machine {
            name: name.into(),
            key: key.to_line(""),
            addresses: addresses.iter().map(|a| (*a).to_owned()).collect(),
            ..Machine::default()
        }
    }

    #[test]
    fn names_and_addresses_lead_to_one_machine() {
        let key = Identity::generate().unwrap().public().clone();
        let mut book = Book::default();
        book.upsert(machine(
            "Desk Top",
            &key,
            &["192.168.1.5:7722", "100.76.1.2"],
        ));
        assert_eq!(book.machines[0].name, "desk-top");
        assert_eq!(book.resolve("desk-top:7722").unwrap().name, "desk-top");
        assert_eq!(book.resolve("DESK-TOP").unwrap().name, "desk-top");
        assert_eq!(book.resolve("100.76.1.2:7722").unwrap().name, "desk-top");
        assert!(book.resolve("desk-top:9999").is_none());
        assert!(book.resolve("other:7722").is_none());
        assert_eq!(
            book.candidates("desk-top:7722"),
            ["192.168.1.5:7722", "100.76.1.2:7722"]
        );
        assert_eq!(
            book.candidates("100.76.1.2:7722"),
            ["100.76.1.2:7722", "192.168.1.5:7722"]
        );
        assert_eq!(book.candidates("other:7722"), ["other:7722"]);
    }

    #[test]
    fn the_same_key_merges_and_names_stay_unique() {
        let one = Identity::generate().unwrap().public().clone();
        let two = Identity::generate().unwrap().public().clone();
        let mut book = Book::default();
        assert_eq!(book.upsert(machine("desk", &one, &["a:1"])), "desk");
        assert_eq!(book.upsert(machine("ignored", &one, &["b:1"])), "desk");
        assert_eq!(book.machines.len(), 1);
        assert_eq!(book.machines[0].addresses, ["b:1", "a:1"]);
        assert_eq!(book.upsert(machine("desk", &two, &["c:1"])), "desk-2");
        assert!(book.rename("desk-2", "desk").is_err());
        book.rename("desk-2", "Studio").unwrap();
        assert_eq!(book.by_key(&two).unwrap().name, "studio");
        assert!(book.remove("studio").is_some());
        assert!(book.by_key(&two).is_none());
    }

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machines.json");
        let key = Identity::generate().unwrap().public().clone();
        let mut book = Book {
            owner: "Anna".into(),
            ..Book::default()
        };
        book.upsert(machine("desk", &key, &["a:1"]));
        book.save(&path).unwrap();
        assert_eq!(Book::load(&path), book);
        std::fs::write(&path, "nonsense").unwrap();
        assert_eq!(Book::load(&path), Book::default());
    }
}
