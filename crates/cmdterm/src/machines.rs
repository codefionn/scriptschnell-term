//! Remote machines, VMs and containers as the settings overlay manages them:
//! serving this machine from the app, the servers it trusts and the keys it
//! lets in, the `firecracker` section of `server.json`, local VMs, and the
//! devcontainer engine and sandbox lists in `settings.json`, and the peers
//! of the VPNs this machine is on.
//!
//! Everything here reads small local files, so it runs on the UI thread,
//! except fetching a server's key, building ready-made VM images and
//! scanning VPNs, which run on threads.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::state::Runtime;
use cmdterm_remote::keys::{self, AuthorizedKey, HostTrust, PublicKey};
use cmdterm_remote::local::{self, LocalVm};
use cmdterm_remote::server::{Server, ServerConfig};
use cmdterm_remote::{Paths, image};
use schnellui::RedrawSignal;
use serde_json::Value;

use crate::ui::{CloneTarget, EnvChoice, InputMode, LoginTarget};
use crate::workspace::Workspace;

/// What the pages show, read again when a page opens and after each change.
#[derive(Clone, Default)]
pub struct MachineFiles {
    /// This machine's key, created on first read.
    pub own_key: Option<PublicKey>,
    pub known_hosts: Vec<(String, PublicKey)>,
    pub allowed: Vec<AuthorizedKey>,
    pub config: ServerConfig,
    /// Why `server.json` did not load, if it did not.
    pub config_error: Option<String>,
    pub vms: Vec<LocalVm>,
    /// `/dev/kvm` opens for reading and writing.
    pub kvm: bool,
    /// Ready-made images that are built, by name.
    pub built: Vec<&'static str>,
    /// Programs a ready-made image build needs that are missing.
    pub missing_tools: Vec<String>,
    /// pasta is installed, so VMs get a network without root.
    pub user_network: bool,
    /// `remote/machines.json`: the machines this one knows by name.
    pub book: cmdterm_remote::book::Book,
    /// The `Host` entries of `~/.ssh/config`, offered on the Remote
    /// machines page as SSH hosts to add. Empty in tests.
    pub ssh_hosts: Vec<String>,
}

/// A field of the Firecracker form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmField {
    Binary,
    Kernel,
    Rootfs,
    StateDir,
    Vcpus,
    MemMib,
    IdleSecs,
}

impl VmField {
    pub const ALL: [VmField; 7] = [
        VmField::Binary,
        VmField::Kernel,
        VmField::Rootfs,
        VmField::StateDir,
        VmField::Vcpus,
        VmField::MemMib,
        VmField::IdleSecs,
    ];

    /// The key in `server.json`'s `firecracker` section.
    pub fn key(self) -> &'static str {
        match self {
            VmField::Binary => "binary",
            VmField::Kernel => "kernel",
            VmField::Rootfs => "rootfs",
            VmField::StateDir => "state_dir",
            VmField::Vcpus => "vcpus",
            VmField::MemMib => "mem_mib",
            VmField::IdleSecs => "idle_secs",
        }
    }

    fn numeric(self) -> bool {
        matches!(self, VmField::Vcpus | VmField::MemMib | VmField::IdleSecs)
    }
}

/// A text field on the pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MachineText {
    Address,
    KeyLine,
    VmName,
    SandboxPath,
    SandboxHost,
    /// A folder for the active project's sandboxes, on the Project page.
    ProjectPath,
    /// The name of a per-project environment variable, on the Project page.
    ProjectEnvName,
    /// The value of a per-project environment variable, on the Project page.
    ProjectEnvValue,
    /// The name and location of a new compute environment, on the Remote
    /// machines page and the Project page.
    ComputeName,
    ComputeLocation,
    /// The host or secret label of a new entry on the project's Allowed or
    /// Blocked page.
    ProjectAnswerHost,
    /// A new project secret on a remote machine, on the Project page: its
    /// name, value, variable and hosts.
    SecretName,
    SecretValue,
    SecretVar,
    SecretHosts,
    Vm(VmField),
}

/// What the user typed, kept across overlay rebuilds.
#[derive(Default)]
pub struct MachineForm {
    pub address: String,
    pub key_line: String,
    pub vm_only: bool,
    pub vm_name: String,
    pub sandbox_path: String,
    pub sandbox_host: String,
    /// Whether the hosts field is being typed in: each key rebuilds the
    /// page to filter the list, and focus stays in the field.
    pub filtering_hosts: bool,
    /// The host removed last, which the hosts page offers to put back.
    pub removed_host: Option<String>,
    /// Whether the allowed-key field is being typed in: the page rebuilds
    /// when it turns empty or not, so the Allow buttons follow, and focus
    /// stays in the field.
    pub typing_key: bool,
    /// The same for the address of a machine to connect to, whose Add
    /// button is off while the field is empty.
    pub typing_address: bool,
    /// Host groups on the Hosts page whose open state the user flipped, by
    /// their index in `HOST_GROUPS` (one past the end is the user's own).
    /// The common groups start closed and the user's own starts open.
    pub flipped_host_groups: Vec<usize>,
    pub project_path: String,
    /// The reference branch typed for a project, by its id, until it is set.
    pub project_base: Option<(u64, String)>,
    /// Name and value typed for a new project environment variable.
    pub project_env_name: String,
    pub project_env_value: String,
    /// Why the last project environment variable Add was refused.
    pub project_env_error: Option<String>,
    /// Why the last project folder Add was refused.
    pub project_path_error: Option<String>,
    /// Name and location typed for a new compute environment.
    pub compute_name: String,
    pub compute_location: String,
    /// Why the last compute environment Add was refused.
    pub compute_error: Option<String>,
    /// The guard picked for a new entry on the project's Allowed or Blocked
    /// page. `None` stands for the first guard.
    pub project_guard: Option<String>,
    /// The host or secret label typed for that entry.
    pub project_answer_host: String,
    /// A new project secret on a remote machine. The value leaves the form
    /// as soon as it is sent.
    pub secret_name: String,
    pub secret_value: String,
    pub secret_var: String,
    pub secret_hosts: String,
    /// Why the last secret was refused.
    pub secret_error: Option<String>,
    /// The Firecracker fields in [`VmField::ALL`] order. Empty until the
    /// first read of `server.json` fills them.
    pub vm: Vec<String>,
}

impl MachineForm {
    fn text_mut(&mut self, field: MachineText) -> &mut String {
        match field {
            MachineText::Address => &mut self.address,
            MachineText::KeyLine => &mut self.key_line,
            MachineText::VmName => &mut self.vm_name,
            MachineText::SandboxPath => &mut self.sandbox_path,
            MachineText::SandboxHost => &mut self.sandbox_host,
            MachineText::ProjectPath => &mut self.project_path,
            MachineText::ProjectEnvName => &mut self.project_env_name,
            MachineText::ProjectEnvValue => &mut self.project_env_value,
            MachineText::ComputeName => &mut self.compute_name,
            MachineText::ComputeLocation => &mut self.compute_location,
            MachineText::ProjectAnswerHost => &mut self.project_answer_host,
            MachineText::SecretName => &mut self.secret_name,
            MachineText::SecretValue => &mut self.secret_value,
            MachineText::SecretVar => &mut self.secret_var,
            MachineText::SecretHosts => &mut self.secret_hosts,
            MachineText::Vm(field) => {
                if self.vm.len() < VmField::ALL.len() {
                    self.vm.resize(VmField::ALL.len(), String::new());
                }
                &mut self.vm[field as usize]
            }
        }
    }

    pub fn vm_text(&self, field: VmField) -> &str {
        self.vm.get(field as usize).map_or("", String::as_str)
    }
}

/// A server key fetched to be trusted.
#[derive(Clone, Debug, Default)]
pub enum Probe {
    #[default]
    Idle,
    Fetching(String),
    /// Not in `known_hosts` yet: shown with its fingerprint to compare.
    Unknown {
        address: String,
        key: Box<PublicKey>,
    },
    Trusted(String),
    /// `known_hosts` lists the address with another key.
    Changed {
        address: String,
        fingerprint: String,
    },
    Failed {
        address: String,
        error: String,
    },
}

/// Why a remote machine could not be used, read from the error text
/// `scriptschnell-term-remote` gives, so the app can say it in words and
/// point to the step that fixes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Its key is not in `known_hosts` yet.
    Untrusted,
    /// Its key is not the one `known_hosts` trusts, with the fingerprint of
    /// the key it shows now (empty when the error did not name it).
    Changed(String),
    /// It refused this machine's key, with its reason.
    Refused(String),
    /// It did not answer, with the reason the system gave.
    Offline(String),
    /// It answered, but turns this address away after too many attempts,
    /// for about this many seconds.
    Busy(u64),
}

impl Trouble {
    /// The trouble `error` names, if it is one of a remote machine's.
    pub fn of(error: &str) -> Option<Self> {
        if error.contains("is not trusted yet") {
            return Some(Self::Untrusted);
        }
        if let Some((_, rest)) = error.split_once(" CHANGED to ") {
            let fingerprint = rest.split_whitespace().next().unwrap_or_default();
            return Some(Self::Changed(fingerprint.trim_end_matches('.').to_owned()));
        }
        if let Some((_, reason)) = error.split_once("server refused login: ") {
            return Some(Self::Refused(first_line(reason).to_owned()));
        }
        if let Some((_, rest)) = error.split_once("could not connect to ") {
            // "could not connect to host:port: Connection refused (os error 111)"
            let reason = rest.split_once(": ").map_or(rest, |(_, reason)| reason);
            return Some(Self::Offline(
                without_os_error(first_line(reason)).to_owned(),
            ));
        }
        if error.contains(" did not resolve") {
            return Some(Self::Offline("unknown host".to_owned()));
        }
        if error.contains("too many attempts") {
            let wait = (error.split_once("try again in "))
                .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
                .unwrap_or(60);
            return Some(Self::Busy(wait));
        }
        // The server hung up during the handshake, as older servers do for
        // an address that tried too often.
        if [
            "server hello",
            "handshake",
            "early eof",
            "unexpected end of file",
            "connection reset",
        ]
        .iter()
        .any(|sign| error.to_ascii_lowercase().contains(sign))
        {
            return Some(Self::Offline("dropped".to_owned()));
        }
        if let Some(at) = error.find(" timed out") {
            let what = error[..at].rsplit(": ").next().unwrap_or("connection");
            return Some(Self::Offline(format!("{} timed out", first_line(what))));
        }
        None
    }

    /// One sentence for a notice about `address`.
    pub fn notice(&self, tr: &'static crate::i18n::Strings, address: &str) -> String {
        match self {
            Self::Untrusted => (tr.remote_untrusted)(address),
            Self::Changed(_) => (tr.remote_changed)(address),
            // The server's own words only when they say more than the
            // sentence does.
            Self::Refused(reason) if reason.contains("not authorized") => {
                (tr.remote_refused)(address, "")
            }
            Self::Refused(reason) => (tr.remote_refused)(address, reason),
            Self::Offline(reason) => (tr.remote_offline)(address, reason_words(tr, reason)),
            Self::Busy(_) => (tr.remote_busy)(address),
        }
    }

    /// A few words for a row that names the machine already.
    pub fn short(&self, tr: &'static crate::i18n::Strings) -> String {
        match self {
            Self::Untrusted => tr.machine_not_trusted.to_owned(),
            Self::Changed(_) => tr.machine_key_changed.to_owned(),
            Self::Refused(_) => tr.machine_refused.to_owned(),
            Self::Offline(reason) => (tr.machine_offline)(reason_words(tr, reason)),
            Self::Busy(_) => tr.machine_busy.to_owned(),
        }
    }
}

/// The system's reason a connection failed in the UI's language, for the
/// common ones; others as the system said them.
fn reason_words<'a>(tr: &'static crate::i18n::Strings, reason: &'a str) -> &'a str {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("refused") {
        tr.reason_refused
    } else if lower.contains("timed out") {
        tr.reason_timed_out
    } else if lower == "unknown host" {
        tr.reason_unknown_host
    } else if lower.contains("unreachable") || lower.contains("no route") {
        tr.reason_unreachable
    } else if lower == "dropped" {
        tr.reason_dropped
    } else {
        reason
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default().trim()
}

/// "Connection refused (os error 111)" without the code, which says
/// nothing the words do not.
pub(crate) fn without_os_error(error: &str) -> &str {
    match error.rfind(" (os error ") {
        Some(at) if error.ends_with(')') => &error[..at],
        _ => error,
    }
}

/// The address of the remote machine `env` runs on, for an
/// `Environment::Remote` under any sandbox or container.
pub fn remote_address(env: &cmdterm_env::Environment) -> Option<&str> {
    match env.base() {
        cmdterm_env::Environment::Remote(target) => Some(&target.address),
        _ => None,
    }
}

/// How often the machines that waiting locations need are checked.
const WAITING_CHECK: std::time::Duration = std::time::Duration::from_secs(20);

/// The least percent of the machine's memory the sandbox settings let a
/// sandboxed terminal hold.
pub const SANDBOX_MEMORY_MIN: u8 = 10;

/// A location to open again once its machine is trusted.
#[derive(Clone, Debug)]
pub struct Reopen {
    pub input: String,
    pub global: bool,
    pub temporary: bool,
}

/// The folders in one directory on another machine, or on this one when
/// it has no folder chooser, for the folder explorer under the project
/// prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folders {
    /// The location of the directory, as typed up to its last `/`.
    pub dir: String,
    pub names: Vec<String>,
    pub loading: bool,
    /// Why the folders could not be listed, as the remote client said it.
    pub problem: Option<String>,
    /// The directory's absolute path there, so Up leaves `~` too.
    pub absolute: Option<String>,
    /// The directory is not there.
    pub missing: bool,
}

/// What checking a trusted machine found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Checking,
    Online,
    Trouble(Trouble),
}

/// A ready-made image build.
#[derive(Clone, Debug)]
pub enum ImageJob {
    /// The step it is on.
    Running(String),
    Failed(String),
    Done,
}

/// State shared with a worker thread. The thread bumps `revision` and wakes
/// the UI, which rebuilds the overlay.
#[derive(Default)]
pub struct Shared<T> {
    value: Arc<Mutex<T>>,
    revision: Arc<AtomicU64>,
    shown: Arc<AtomicU64>,
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            revision: self.revision.clone(),
            shown: self.shown.clone(),
        }
    }
}

impl<T: Clone + Default> Shared<T> {
    pub fn get(&self) -> T {
        self.value.lock().map(|v| v.clone()).unwrap_or_default()
    }

    fn update(&self, change: impl FnOnce(&mut T)) {
        if let Ok(mut value) = self.value.lock() {
            change(&mut value);
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn set(&self, value: T) {
        self.update(|slot| *slot = value);
    }

    /// True once after the thread changed it. Allocation-free, called per
    /// poll.
    pub fn changed(&self) -> bool {
        let revision = self.revision.load(Ordering::Acquire);
        self.shown.swap(revision, Ordering::AcqRel) != revision
    }
}

/// The project secrets a remote machine keeps for one project: names,
/// variables and hosts, never values.
#[derive(Clone, Debug, Default)]
pub enum RemoteSecrets {
    #[default]
    Unknown,
    Loading,
    Loaded {
        project: u64,
        entries: Vec<cmdterm_remote::vault::EntryInfo>,
    },
    Failed {
        project: u64,
        error: String,
    },
}

/// What the last VPN scan found.
#[derive(Clone, Default)]
pub struct VpnScan {
    pub scanning: bool,
    /// Every VPN scriptschnell-term knows, in [`Vpn::ALL`] order. Empty
    /// before the first scan.
    ///
    /// [`Vpn::ALL`]: crate::vpn::Vpn::ALL
    pub networks: Vec<crate::vpn::Network>,
}

/// How long after Set up turns into Start a press on it counts as the end of
/// the same double click.
const ARM_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);

/// The settings overlay's remote, VM and container state.
#[derive(Default)]
pub struct MachinesUi {
    pub files: MachineFiles,
    /// When the machines that waiting locations need were last checked.
    pub waiting_checked: Option<std::time::Instant>,
    /// What the last check of each trusted machine found, by address.
    pub reach: Shared<BTreeMap<String, Reach>>,
    /// The addresses of the trusted machines, as locations carry them.
    pub known: Vec<String>,
    /// The names of the machines of the book, for the palette.
    pub offered: Vec<String>,
    /// Whether `known` was read since the app started.
    pub known_loaded: bool,
    /// The machine whose Forget, or the allowed key (`key:` and its
    /// fingerprint) whose Remove, was clicked once: the second click acts.
    pub forget_armed: Option<String>,
    /// The folders under the directory a remote location in the palette's
    /// project prompt names.
    pub folders: Shared<Folders>,
    pub form: MachineForm,
    pub probe: Shared<Probe>,
    pub vpn: Shared<VpnScan>,
    /// The active remote project's secrets, as its server lists them.
    pub secrets: Shared<RemoteSecrets>,
    /// Ready-made image builds, by image name.
    pub jobs: Shared<BTreeMap<&'static str, ImageJob>>,
    /// Finished builds already applied to the server and the page.
    applied: Vec<&'static str>,
    /// Whether the VM page shows the hand-edited Firecracker settings.
    pub advanced: bool,
    /// The ready-made image whose Set up was pressed once: its row says
    /// what setting it up downloads, and a second press starts it.
    pub armed: Option<&'static str>,
    /// When `armed` was set: a second press sooner than
    /// [`ARM_SETTLE`] after it is the end of a double click, not a choice.
    armed_at: Option<std::time::Instant>,
    /// Kept open so the copied key stays on the clipboard.
    pub(crate) clipboard: schnellui::platform::SystemClipboard,
    /// Pairing, single sign-on and the book on the Remote machines page.
    pub pairing: crate::pairing::PairingUi,
}

/// This machine serving others from inside the app.
pub struct Serving {
    pub server: Arc<Server>,
    pub bound: SocketAddr,
    /// The address asked for, to bind again after a config change.
    pub address: String,
    /// What paired devices ask of this desktop's project list.
    pub projects: Arc<crate::served::ServedProjects>,
}

fn read_files(paths: &Paths, engine: Option<&str>) -> MachineFiles {
    let own_key = paths.load_identity().ok().map(|id| id.public().clone());
    // Keys made before the keyring held them go there once per run, on a
    // thread, since a locked keyring waits for its password.
    static KEPT: std::sync::Once = std::sync::Once::new();
    KEPT.call_once(|| {
        let paths = paths.clone();
        std::thread::spawn(move || paths.keep_identity());
    });
    let (config, config_error) = match ServerConfig::load(paths) {
        Ok(config) => (config, None),
        Err(error) => (ServerConfig::default(), Some(error.to_string())),
    };
    let vms = config
        .firecracker
        .as_ref()
        .map(local::local_vms)
        .unwrap_or_default();
    let kvm = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .is_ok();
    let built = image::PRESETS
        .iter()
        .filter(|preset| image::rootfs_path(paths, preset).is_file())
        .map(|preset| preset.name)
        .collect();
    MachineFiles {
        built,
        missing_tools: image::missing_tools(engine),
        user_network: image::user_network_available(),
        own_key,
        known_hosts: keys::known_hosts_list(&paths.known_hosts()).unwrap_or_default(),
        allowed: keys::authorized_list(&paths.authorized_keys()).unwrap_or_default(),
        config,
        config_error,
        vms,
        kvm,
        book: cmdterm_remote::book::Book::load(&paths.book()),
        ssh_hosts: user_ssh_hosts(),
    }
}

/// The addresses this machine has a trusted key for: those of
/// `known_hosts` and the machines of the book by their names, written the
/// way locations carry them (`laptop:7722`).
fn trusted_addresses(paths: &Paths) -> Vec<String> {
    let mut list: Vec<String> = keys::known_hosts_list(&paths.known_hosts())
        .unwrap_or_default()
        .into_iter()
        .map(|(address, _)| address)
        .collect();
    let book = cmdterm_remote::book::Book::load(&paths.book());
    for machine in &book.machines {
        if machine.kind != cmdterm_remote::book::Kind::Ssh {
            let address = cmdterm_env::RemoteTarget::new(&machine.name).address;
            if !list.contains(&address) {
                list.push(address);
            }
        }
    }
    list
}

/// The machines the palette and the clone dialog offer: those of the Remote
/// machines page, by name.
fn offered_machines(paths: &Paths) -> Vec<String> {
    (cmdterm_remote::book::Book::load(&paths.book()).machines)
        .into_iter()
        .filter(|m| m.kind != cmdterm_remote::book::Kind::Ssh)
        .map(|m| m.name)
        .collect()
}

/// The hosts `~/.ssh/config` names. None in tests, which must not read the
/// user's files.
fn user_ssh_hosts() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map(|home| std::path::PathBuf::from(home).join(".ssh").join("config"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|config| ssh_config_hosts(&config))
        .unwrap_or_default()
}

/// The Firecracker form filled from `server.json`, or with defaults that
/// keep VM disks under the config directory.
fn vm_form(paths: &Paths, config: &ServerConfig) -> Vec<String> {
    match &config.firecracker {
        Some(fc) => vec![
            fc.binary.clone(),
            fc.kernel.display().to_string(),
            fc.rootfs
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            fc.state_dir.display().to_string(),
            fc.vcpus.to_string(),
            fc.mem_mib.to_string(),
            fc.idle_secs.to_string(),
        ],
        None => vec![
            "firecracker".into(),
            String::new(),
            String::new(),
            paths.data.join("vms").display().to_string(),
            "2".into(),
            "1024".into(),
            "1800".into(),
        ],
    }
}

/// The VMs of this machine: the ones set up and the built images, which
/// start one on first use.
fn vm_names(paths: &Paths) -> Vec<String> {
    let mut vms: Vec<String> = ServerConfig::load(paths)
        .ok()
        .and_then(|config| config.firecracker)
        .map(|fc| {
            local::local_vms(&fc)
                .into_iter()
                .map(|vm| vm.name)
                .collect()
        })
        .unwrap_or_default();
    for preset in &image::PRESETS {
        if image::rootfs_path(paths, preset).is_file() && !vms.iter().any(|n| n == preset.name) {
            vms.push(preset.name.to_owned());
        }
    }
    vms
}

/// The hosts an `ssh_config` names in its `Host` lines, without the
/// patterns, which name no one host.
pub(crate) fn ssh_config_hosts(config: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in config.lines() {
        let line = line.trim();
        let Some((key, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        for host in rest.split(|c: char| c.is_whitespace() || c == '=') {
            let host = host.trim_matches('"');
            if host.is_empty()
                || host.contains(['*', '?', '!'])
                || !cmdterm_env::valid_ssh_destination(host)
                || hosts.iter().any(|known| known == host)
            {
                continue;
            }
            hosts.push(host.to_owned());
        }
    }
    hosts
}

/// Lists the folders of `path` in `env` through its shell, with the
/// directory's absolute path first.
fn list_folders(env: &cmdterm_env::Environment, path: &std::path::Path) -> Folders {
    // `~` is the home there, which only a shell there knows. A folder that
    // is not there exits with 3.
    let script = r#"p=$1; case $p in "~"*) p="$HOME${p#"~"}";; esac; cd -- "$p" 2>/dev/null || exit 3; pwd -P; ls -1Ap"#;
    let output = env
        .command("sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(path.as_os_str())
        .output();
    match output {
        // The client exits with 255 when it cannot reach or log in to the
        // machine.
        Ok(out) if out.status.code() == Some(255) => Folders {
            problem: Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            ..Folders::default()
        },
        Ok(out) if out.status.code() == Some(3) => Folders {
            missing: true,
            ..Folders::default()
        },
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines();
            // A folder name has no `/`, so only the path starts with one.
            let absolute = (lines.clone().next())
                .filter(|line| line.starts_with('/'))
                .map(str::to_owned);
            if absolute.is_some() {
                lines.next();
            }
            Folders {
                names: (lines.filter_map(|line| line.strip_suffix('/')))
                    .map(str::to_owned)
                    .collect(),
                absolute,
                ..Folders::default()
            }
        }
        Err(error) => Folders {
            problem: Some(error.to_string()),
            ..Folders::default()
        },
    }
}

/// Lists the folders of `path` on this machine.
fn list_local_folders(path: &std::path::Path) -> Folders {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Folders {
                missing: true,
                ..Folders::default()
            };
        }
        Err(error) => {
            return Folders {
                problem: Some(error.to_string()),
                ..Folders::default()
            };
        }
    };
    Folders {
        names: (entries.flatten())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        absolute: (std::fs::canonicalize(path).ok())
            .map(|path| path.to_string_lossy().into_owned()),
        ..Folders::default()
    }
}

/// Creates the folder `path` and the ones above it in `env`.
fn make_folder(env: &cmdterm_env::Environment, path: &std::path::Path) -> Result<(), String> {
    let script = r#"p=$1; case $p in "~"*) p="$HOME${p#"~"}";; esac; mkdir -p -- "$p""#;
    let out = env
        .command("sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(path.as_os_str())
        .output()
        .map_err(|error| error.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    let why = why
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    Err(without_os_error(why.trim()).to_owned())
}

fn wake_up(wake: &Arc<OnceLock<RedrawSignal>>) {
    if let Some(signal) = wake.get() {
        signal.request_redraw();
    }
}

impl Workspace {
    /// This run's remote configuration: `remote/` of the configuration
    /// and data directories.
    pub fn remote_paths(&self) -> Paths {
        Paths::of(&self.borrow().dirs)
    }

    /// Reads keys, hosts, `server.json` and local VMs again for the pages.
    pub fn refresh_machines(&self) {
        let paths = self.remote_paths();
        let engine = self.borrow().settings.container_engine.clone();
        let files = read_files(&paths, engine.as_deref());
        let mut inner = self.borrow_mut();
        let ui = &mut inner.settings_ui.machines;
        if ui.form.vm.is_empty() {
            ui.form.vm = vm_form(&paths, &files.config);
        }
        ui.known = trusted_addresses(&paths);
        ui.offered = offered_machines(&paths);
        ui.known_loaded = true;
        ui.files = files;
        inner.dirty.settings = true;
        // Waiting locations say whether their machine is still trusted.
        if !inner.state.waiting.is_empty() {
            inner.dirty.sidebar = true;
            inner.dirty.main = true;
        }
    }

    /// Mirrors a text field. The field keeps its own text, so this sets no
    /// dirty flag.
    pub fn set_machine_text(&self, field: MachineText, value: &str) {
        let mut inner = self.borrow_mut();
        let text = inner.settings_ui.machines.form.text_mut(field);
        let was_empty = text.trim().is_empty();
        text.clear();
        text.push_str(value);
        // The Allow and Add buttons are off while their field is empty.
        if was_empty != value.trim().is_empty()
            && matches!(field, MachineText::KeyLine | MachineText::Address)
        {
            inner.dirty.settings = true;
        }
        // The field typed in holds the settings' focus ref, and no other
        // control does.
        match field {
            MachineText::KeyLine => {
                inner.release_settings_focus();
                inner.settings_ui.machines.form.typing_key = true;
            }
            MachineText::Address => {
                inner.release_settings_focus();
                inner.settings_ui.machines.form.typing_address = true;
            }
            // It also filters the list under it.
            MachineText::SandboxHost => {
                inner.release_settings_focus();
                inner.settings_ui.machines.form.filtering_hosts = true;
                inner.dirty.settings = true;
            }
            _ => {}
        }
        // A failed connection's error goes once the address changes, so it
        // never names an address the field no longer holds.
        if field == MachineText::Address
            && matches!(inner.settings_ui.machines.probe.get(), Probe::Failed { .. })
        {
            inner.settings_ui.machines.probe.set(Probe::Idle);
            inner.dirty.settings = true;
        }
    }

    /// Puts this machine's public key line on the clipboard, to paste into
    /// a server's allowed keys.
    pub fn copy_own_key(&self) {
        let paths = self.remote_paths();
        let line = match std::fs::read_to_string(paths.identity().with_extension("pub")) {
            Ok(line) => line.trim().to_owned(),
            Err(error) => {
                self.toast_failed((self.tr().error)(&error.to_string()));
                return;
            }
        };
        let copied = self
            .borrow_mut()
            .settings_ui
            .machines
            .clipboard
            .write_text(line);
        match copied {
            Ok(()) => self.toast_done(self.tr().key_copied),
            Err(error) => self.toast_failed((self.tr().error)(&error.to_string())),
        }
    }

    /// Puts a shell command on the clipboard, such as the one that
    /// installs a missing agent.
    pub fn copy_command(&self, command: String) {
        let copied = self
            .borrow_mut()
            .settings_ui
            .machines
            .clipboard
            .write_text(command);
        match copied {
            Ok(()) => self.toast_done(self.tr().command_copied),
            Err(error) => self.toast_failed((self.tr().error)(&error.to_string())),
        }
    }

    // --- serving ---------------------------------------------------------------

    /// Serves this machine on `address` until [`Workspace::stop_serving`].
    /// Returns the bound address and the host key fingerprint.
    pub fn serve(&self, address: &str) -> std::io::Result<(SocketAddr, String)> {
        self.stop_serving();
        let server = Server::new(self.remote_paths())?;
        self.start_server(server, address)
    }

    fn start_server(
        &self,
        server: Arc<Server>,
        address: &str,
    ) -> std::io::Result<(SocketAddr, String)> {
        let paths = self.remote_paths();
        // The app serves a desktop: one person, whose paired devices see
        // and add its projects.
        server.set_personal(true);
        let settings = self.borrow().settings_store.path().to_path_buf();
        let ssh_program = self.borrow().ssh_program().map(str::to_owned);
        let projects = crate::served::ServedProjects::new(
            paths.app_state(),
            settings,
            ssh_program,
            self.redraw_handle(),
        );
        server.set_project_host(Arc::new(crate::served::AppProjects(projects.clone())));
        let hook = projects.clone();
        server.set_on_change(Arc::new(move |change| hook.changed(change)));
        let bound = server.spawn(address)?;
        let vpn: Vec<std::net::IpAddr> =
            (self.borrow().settings_ui.machines.vpn.get().networks.iter())
                .filter_map(|network| network.this.as_ref())
                .flat_map(|this| this.ips.iter().copied())
                .collect();
        server.set_advertise(crate::served::reachable_addresses(bound, &vpn));
        let fingerprint = server.public_key().fingerprint();
        self.borrow_mut().serving = Some(Serving {
            server,
            bound,
            address: address.to_owned(),
            projects,
        });
        Ok((bound, fingerprint))
    }

    pub fn stop_serving(&self) {
        let serving = self.borrow_mut().serving.take();
        if let Some(serving) = serving {
            serving.server.stop();
        }
    }

    /// Where this machine is served, if it is.
    #[cfg(test)]
    pub fn serving_on(&self) -> Option<SocketAddr> {
        self.borrow().serving.as_ref().map(|s| s.bound)
    }

    /// Starts serving when the settings say so. Called once at startup.
    pub fn serve_from_settings(&self) {
        let (serve, listen) = {
            let inner = self.borrow();
            (
                inner.settings.remote.serve,
                inner.settings.remote.listen.clone(),
            )
        };
        if serve && let Err(error) = self.serve(&listen) {
            self.notify((self.tr().serve_failed)(&error.to_string()));
        }
    }

    /// The Serve switch: starts or stops serving and remembers it.
    pub fn set_serving(&self, on: bool) {
        if on {
            let listen = self.borrow().settings.remote.listen.clone();
            match self.serve(&listen) {
                Ok((bound, _)) => self.toast_done((self.tr().serving_on)(&bound.to_string())),
                Err(error) => {
                    self.toast_failed((self.tr().serve_failed)(&error.to_string()));
                    self.refresh_machines();
                    return;
                }
            }
        } else {
            self.stop_serving();
            self.toast_done(self.tr().toast_stopped_serving);
        }
        self.borrow_mut().settings.remote.serve = on;
        self.save_settings();
        self.refresh_machines();
    }

    /// Serves again with a changed `server.json`, if serving. What clients
    /// run here goes on, and they connect again by themselves.
    fn reload_server(&self) {
        let Some((old, address)) = (self.borrow().serving.as_ref())
            .map(|serving| (serving.server.clone(), serving.address.clone()))
        else {
            return;
        };
        let served = Server::succeeding(&old).and_then(|next| {
            old.hand_over(&next);
            self.borrow_mut().serving = None;
            self.start_server(next.clone(), &address)
                .inspect_err(|_| next.stop())
        });
        if let Err(error) = served {
            self.toast_failed((self.tr().serve_failed)(&error.to_string()));
        }
    }

    /// Edits `server.json`, reports a bad result, and serves again with it.
    fn edit_server_config(&self, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> bool {
        let result = ServerConfig::edit(&self.remote_paths(), edit);
        let ok = match result {
            Ok(_) => {
                self.reload_server();
                true
            }
            Err(error) => {
                self.toast_failed((self.tr().config_not_saved)(&error.to_string()));
                false
            }
        };
        self.refresh_machines();
        ok
    }

    /// Whether clients may run commands on this machine itself, or only in
    /// its VMs.
    pub fn set_offer_host(&self, on: bool) {
        let saved = self.edit_server_config(|map| {
            map.insert("offer_host".into(), on.into());
        });
        if saved {
            self.toast_done(self.tr().toast_saved);
        }
    }

    /// Whether clients may ask which repositories this machine has, to show
    /// them in their sidebars.
    pub fn set_share_projects(&self, on: bool) {
        let saved = self.edit_server_config(|map| {
            map.insert("share_projects".into(), on.into());
        });
        if saved {
            self.toast_done(self.tr().toast_saved);
        }
    }

    /// Whether web servers this machine is linked to (scriptschnell-term-web) may run
    /// channels on this machine itself, or only in its VMs.
    pub fn set_web_links_vm_only(&self, on: bool) {
        let saved = self.edit_server_config(|map| {
            map.insert("web_links_vm_only".into(), on.into());
        });
        if saved {
            self.toast_done(self.tr().toast_saved);
        }
    }

    // --- machines this one connects to -----------------------------------------

    /// Whether terminals on remote machines sign with this machine's keys
    /// and reach its SSH agent: `remote.forward_signing` and
    /// `remote.forward_ssh_agent`.
    pub fn forwards_on(&self) -> (bool, bool) {
        let inner = self.borrow();
        let remote = &inner.settings.remote;
        (remote.forward_signing, remote.forward_ssh_agent)
    }

    /// Turns `remote.forward_signing` on or off for terminals started
    /// afterwards.
    pub fn set_forward_signing(&self, on: bool) {
        self.set_forward(|remote| &mut remote.forward_signing, on);
    }

    /// Turns `remote.forward_ssh_agent` on or off for terminals started
    /// afterwards.
    pub fn set_forward_ssh_agent(&self, on: bool) {
        self.set_forward(|remote| &mut remote.forward_ssh_agent, on);
    }

    fn set_forward(&self, field: fn(&mut crate::state::RemoteSettings) -> &mut bool, on: bool) {
        {
            let mut inner = self.borrow_mut();
            let value = field(&mut inner.settings.remote);
            if *value == on {
                return;
            }
            *value = on;
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Fetches the key of the server typed into the address field, on a
    /// thread, to show its fingerprint before trusting it.
    pub fn probe_machine(&self) {
        let typed = self
            .borrow()
            .settings_ui
            .machines
            .form
            .address
            .trim()
            .to_owned();
        if typed.is_empty() {
            return;
        }
        let address = cmdterm_env::RemoteTarget::new(&typed).address;
        let paths = self.remote_paths();
        let slot = self.borrow().settings_ui.machines.probe.clone();
        let wake = self.redraw_handle();
        slot.set(Probe::Fetching(address.clone()));
        self.borrow_mut().dirty.settings = true;
        std::thread::spawn(move || {
            let probe = match cmdterm_remote::client::fetch_host_key(&paths, &address) {
                Ok((_, HostTrust::Trusted)) => Probe::Trusted(address),
                Ok((key, HostTrust::Unknown)) => Probe::Unknown {
                    address,
                    key: Box::new(key),
                },
                Ok((key, HostTrust::Changed)) => Probe::Changed {
                    address,
                    fingerprint: key.fingerprint(),
                },
                Err(error) => Probe::Failed {
                    address,
                    error: error.to_string(),
                },
            };
            slot.set(probe);
            wake_up(&wake);
        });
    }

    /// Trusts the key the probe fetched, after the user compared it.
    pub fn trust_probed(&self) {
        let slot = self.borrow().settings_ui.machines.probe.clone();
        if let Probe::Unknown { address, key } = slot.get() {
            let paths = self.remote_paths();
            match keys::trust_host(&paths.known_hosts(), &address, &key) {
                Ok(()) => {
                    self.book_trusted(&address, &key);
                    slot.set(Probe::Idle);
                    self.borrow_mut().settings_ui.machines.form.address.clear();
                    self.toast_done((self.tr().toast_trusted)(&address));
                    // The projects that failed for want of this trust open
                    // now, as if asked again.
                    if self.retry_open(&address) {
                        return;
                    }
                }
                Err(error) => self.toast_failed((self.tr().config_not_saved)(&error.to_string())),
            }
        }
        self.refresh_machines();
        self.check_machines();
    }

    /// Shows what fixes `trouble` with the machine at `address` after
    /// opening `reopen` failed: an untrusted machine's key, fetched to
    /// compare and trust, after which `reopen` opens again; for a machine
    /// that refused this one's key, the page with Copy key.
    /// Keeps `reopen` in the sidebar until its machine lets this one in,
    /// and shows what fixes `trouble`: an untrusted machine's key, fetched
    /// to compare and trust; for a machine that refused this one's key or
    /// changed its own, the Remote machines page. An offline machine is
    /// checked again now and then.
    pub fn offer_fix(&self, address: &str, trouble: &Trouble, reopen: Reopen, error: &str) {
        {
            let mut inner = self.borrow_mut();
            let waiting = &mut inner.state.waiting;
            waiting.retain(|w| w.input != reopen.input);
            waiting.push(crate::state::WaitingOpen {
                address: address.to_owned(),
                input: reopen.input,
                global: reopen.global,
                temporary: reopen.temporary,
                error: error.to_owned(),
            });
            inner.settings_ui.machines.waiting_checked = Some(std::time::Instant::now());
            inner.dirty.sidebar = true;
            inner.dirty.main = true;
        }
        self.save();
        match trouble {
            Trouble::Untrusted => {
                self.borrow_mut().settings_ui.machines.form.address = address.to_owned();
                self.show_settings_section(crate::ui::SettingsSection::Remote);
                self.open_settings();
                self.refresh_machines();
                self.probe_machine();
            }
            Trouble::Refused(_) | Trouble::Changed(_) => {
                self.show_settings_section(crate::ui::SettingsSection::Remote);
                self.open_settings();
                self.refresh_machines();
            }
            Trouble::Offline(_) | Trouble::Busy(_) => {}
        }
    }

    /// Opens the locations waiting for the machine at `address` again, as
    /// Try again does. Whether there were any.
    pub fn retry_open(&self, address: &str) -> bool {
        let reopen: Vec<crate::state::WaitingOpen> = {
            let mut inner = self.borrow_mut();
            let (ready, wait) = std::mem::take(&mut inner.state.waiting)
                .into_iter()
                .partition(|w| w.address == address);
            inner.state.waiting = wait;
            inner.dirty.sidebar = true;
            inner.dirty.main = true;
            ready
        };
        if reopen.is_empty() {
            return false;
        }
        self.save();
        self.close_settings();
        for waiting in reopen {
            self.reopen(&Reopen {
                input: waiting.input,
                global: waiting.global,
                temporary: waiting.temporary,
            });
        }
        true
    }

    /// Opens Remote machines with `address` typed and its key fetched, to
    /// compare and trust it, as the project prompt's Trust… does.
    pub fn compare_machine_key(&self, address: &str) {
        self.close_palette();
        self.borrow_mut().settings_ui.machines.form.address = address.to_owned();
        self.show_settings_section(crate::ui::SettingsSection::Remote);
        self.open_settings();
        self.refresh_machines();
        self.probe_machine();
    }

    /// Drops a location from the waiting ones, as its Remove does.
    pub fn drop_waiting(&self, input: &str) {
        {
            let mut inner = self.borrow_mut();
            inner.state.waiting.retain(|w| w.input != input);
            inner.dirty.sidebar = true;
            inner.dirty.main = true;
        }
        self.save();
    }

    /// Opens the locations that waited for their machine once a check found
    /// the machine letting this one in. Cold: runs when a check ends.
    pub fn reopen_reached(&self) {
        let ready: Vec<String> = {
            let inner = self.borrow();
            let reach = inner.settings_ui.machines.reach.get();
            let mut ready: Vec<String> = (inner.state.waiting.iter())
                .filter(|w| reach.get(&w.address) == Some(&Reach::Online))
                .map(|w| w.address.clone())
                .collect();
            ready.dedup();
            ready
        };
        for address in ready {
            self.retry_open(&address);
        }
    }

    /// Checks the machines that waiting locations need every
    /// [`WAITING_CHECK`], so they open once the machine is back. Cold:
    /// one clock read per poll while something waits.
    pub fn check_waiting(&self) {
        // Once, so the rail can tell projects on machines no longer trusted.
        if !self.borrow().settings_ui.machines.known_loaded {
            self.load_known_machines();
        }
        let due = {
            let inner = self.borrow();
            !inner.state.waiting.is_empty()
                && (inner.settings_ui.machines.waiting_checked)
                    .is_none_or(|at| at.elapsed() >= WAITING_CHECK)
        };
        if !due {
            return;
        }
        // A machine that turns this one away says how long; asking sooner
        // would only extend that. Read only once a check is due.
        let busy = {
            let inner = self.borrow();
            let reach = inner.settings_ui.machines.reach.get();
            let longest = (inner.state.waiting.iter())
                .filter_map(|w| match reach.get(&w.address) {
                    Some(Reach::Trouble(Trouble::Busy(wait))) => Some(*wait),
                    _ => None,
                })
                .max();
            longest.zip(inner.settings_ui.machines.waiting_checked)
        };
        if let Some((wait, at)) = busy
            && at.elapsed() < std::time::Duration::from_secs(wait)
        {
            return;
        }
        self.load_known_machines();
        let addresses: Vec<String> = {
            let mut inner = self.borrow_mut();
            inner.settings_ui.machines.waiting_checked = Some(std::time::Instant::now());
            inner.dirty.sidebar = true;
            inner.dirty.main = true;
            inner
                .state
                .waiting
                .iter()
                .map(|w| w.address.clone())
                .collect()
        };
        self.check_addresses(addresses);
    }

    /// Opens `reopen` the way it was asked for the first time.
    pub fn reopen(&self, reopen: &Reopen) {
        if reopen.global {
            self.open_global_session(&reopen.input);
        } else if reopen.temporary {
            self.add_temporary_project(&reopen.input);
        } else {
            self.add_project(&reopen.input);
        }
    }

    /// Checks on a thread whether each trusted machine answers and lets
    /// this one in, for the rows of the Remote machines page. Cold: runs
    /// when the page opens.
    pub fn check_machines(&self) {
        let paths = self.remote_paths();
        let hosts = trusted_addresses(&paths);
        let slot = self.borrow().settings_ui.machines.reach.clone();
        // Forgotten machines go.
        slot.update(|reach| reach.retain(|address, _| hosts.contains(address)));
        self.check_addresses(hosts);
    }

    /// Checks whether each of `addresses` answers and lets this one in, on
    /// a thread per machine. One still being checked is left alone.
    fn check_addresses(&self, hosts: Vec<String>) {
        let paths = self.remote_paths();
        let slot = self.borrow().settings_ui.machines.reach.clone();
        let previous = slot.get();
        let mut fresh = Vec::new();
        slot.update(|reach| {
            for address in hosts {
                if reach.get(&address) != Some(&Reach::Checking) {
                    reach.insert(address.clone(), Reach::Checking);
                    fresh.push(address);
                }
            }
        });
        // What failed opens found out about each machine: a changed or
        // refused key the row's own check has not seen yet.
        let serious = |trouble: &Trouble| {
            matches!(
                trouble,
                Trouble::Changed(_) | Trouble::Refused(_) | Trouble::Untrusted
            )
        };
        let opened: Vec<(String, Trouble)> = {
            let inner = self.borrow();
            let projects = (inner.state.projects.iter()).filter_map(|project| {
                let address = remote_address(&project.env)?;
                let trouble = Trouble::of(inner.errors.get(&project.id)?)?;
                Some((address.to_owned(), trouble))
            });
            let waiting = (inner.state.waiting.iter())
                .filter_map(|w| Some((w.address.clone(), Trouble::of(&w.error)?)));
            projects
                .chain(waiting)
                .filter(|(_, trouble)| serious(trouble))
                .collect()
        };
        let wake = self.redraw_handle();
        for address in fresh {
            let (paths, slot, wake) = (paths.clone(), slot.clone(), wake.clone());
            let before = match previous.get(&address) {
                Some(reach @ Reach::Trouble(trouble)) if serious(trouble) => Some(reach.clone()),
                _ => (opened.iter())
                    .find(|(known, _)| *known == address)
                    .map(|(_, trouble)| Reach::Trouble(trouble.clone())),
            };
            std::thread::spawn(move || {
                let found = match cmdterm_remote::client::connect(&paths, &address) {
                    Ok(_) => Reach::Online,
                    Err(error) => Trouble::of(&error.to_string()).map_or_else(
                        || Reach::Trouble(Trouble::Offline(error.to_string())),
                        Reach::Trouble,
                    ),
                };
                // A server that turns this address away for a while says
                // nothing new about a key it refused or one that changed:
                // that diagnosis stays.
                let turned_away = matches!(&found, Reach::Trouble(Trouble::Busy(_)))
                    || matches!(&found, Reach::Trouble(Trouble::Offline(reason)) if reason == "dropped");
                let found = match before {
                    Some(
                        known @ Reach::Trouble(
                            Trouble::Changed(_) | Trouble::Refused(_) | Trouble::Untrusted,
                        ),
                    ) if turned_away => known,
                    _ => found,
                };
                slot.update(|reach| {
                    reach.insert(address, found);
                });
                wake_up(&wake);
            });
        }
    }

    /// Lists the folders of the directory `typed` names up to its last
    /// `/`, on a thread, when it is a location on another machine, or on
    /// this one while the palette's folder explorer stands in for a missing
    /// folder chooser. Cold: runs when the typed directory changes.
    pub fn browse_folders(&self, typed: &str) {
        let (slot, explore, ssh_program) = {
            let inner = self.borrow();
            (
                inner.settings_ui.machines.folders.clone(),
                inner.palette.explore,
                inner.ssh_program().map(str::to_owned),
            )
        };
        let Some((dir, _)) = typed.trim().rsplit_once('/') else {
            return;
        };
        let dir = format!("{dir}/");
        if slot.get().dir == dir {
            return;
        }
        let Some((mut env, path)) = crate::workspace::parse_location(&dir) else {
            return;
        };
        if env.is_local() && !explore {
            return;
        }
        if let (cmdterm_env::Environment::Ssh(target), Some(program)) = (&mut env, ssh_program) {
            target.program = Some(program);
        }
        slot.set(Folders {
            dir: dir.clone(),
            loading: true,
            ..Folders::default()
        });
        let wake = self.redraw_handle();
        std::thread::spawn(move || {
            let mut found = if env.is_local() {
                list_local_folders(&path)
            } else {
                list_folders(&env, &path)
            };
            found.dir = dir;
            found
                .names
                .sort_by_key(|name| (name.starts_with('.'), name.to_lowercase()));
            found.names.truncate(500);
            slot.update(|folders| {
                // A newer directory was typed meanwhile: it has its own.
                if folders.dir == found.dir {
                    *folders = found;
                }
            });
            wake_up(&wake);
        });
    }

    /// Creates the folder named in the palette's new folder input inside
    /// the folder the explorer shows, on a thread, and moves the explorer
    /// into it once it is there. A failure shows as a notice.
    pub fn create_palette_folder(&self) {
        let (location, name, ssh_program) = {
            let inner = self.borrow();
            let Some(name) = inner.palette.new_folder.as_deref() else {
                return;
            };
            (
                inner.palette.location(),
                name.trim().to_owned(),
                inner.ssh_program().map(str::to_owned),
            )
        };
        if crate::ui::folder_name_problem(&name, self.tr()).is_some() || name.is_empty() {
            return;
        }
        let Some((dir, _)) = location.rsplit_once('/') else {
            return;
        };
        let target = format!("{dir}/{name}");
        let Some((mut env, path)) = crate::workspace::parse_location(&target) else {
            return;
        };
        if let (cmdterm_env::Environment::Ssh(ssh), Some(program)) = (&mut env, ssh_program) {
            ssh.program = Some(program);
        }
        let (sender, failures, wake) = {
            let inner = self.borrow();
            (
                inner.picked_folders.0.clone(),
                inner.open_failures.0.clone(),
                self.redraw_handle(),
            )
        };
        let tr = self.tr();
        std::thread::spawn(move || {
            let made = if env.is_local() {
                std::fs::create_dir_all(&path).map_err(|error| error.to_string())
            } else {
                make_folder(&env, &path)
            };
            let sent = match made {
                Ok(()) => sender
                    .send((
                        crate::workspace::FolderTarget::PaletteExplorer,
                        std::path::PathBuf::from(format!("{target}/")),
                    ))
                    .is_ok(),
                Err(why) => failures
                    .send((tr.folder_create_failed)(&name, &why))
                    .is_ok(),
            };
            if sent {
                wake_up(&wake);
            }
        });
    }

    /// Reads which machines this one trusts, for the palette's entries.
    /// Cold: once per opening of the palette.
    pub fn load_known_machines(&self) {
        let paths = self.remote_paths();
        let (known, offered) = (trusted_addresses(&paths), offered_machines(&paths));
        let mut inner = self.borrow_mut();
        inner.settings_ui.machines.known = known;
        inner.settings_ui.machines.offered = offered;
        inner.settings_ui.machines.known_loaded = true;
    }

    pub fn dismiss_probe(&self) {
        self.borrow().settings_ui.machines.probe.set(Probe::Idle);
        self.borrow_mut().dirty.settings = true;
    }

    /// Removes a server from `known_hosts`. Its key has to be trusted again.
    /// Forget on a trusted machine's row: the first click asks, by turning
    /// the button into a confirmation; the second forgets.
    pub fn forget_machine_clicked(&self, address: &str) {
        let confirmed = {
            let mut inner = self.borrow_mut();
            let ui = &mut inner.settings_ui.machines;
            let confirmed = ui.forget_armed.as_deref() == Some(address);
            ui.forget_armed = (!confirmed).then(|| address.to_owned());
            inner.dirty.settings = true;
            confirmed
        };
        if confirmed {
            // A machine forgotten for its changed key is fetched again at
            // once, to compare its new key and trust it.
            let changed = matches!(
                self.borrow().settings_ui.machines.reach.get().get(address),
                Some(Reach::Trouble(Trouble::Changed(_)))
            );
            self.forget_machine(address);
            if changed {
                self.borrow_mut().settings_ui.machines.form.address = address.to_owned();
                self.probe_machine();
            }
        }
    }

    pub fn forget_machine(&self, address: &str) {
        let paths = self.remote_paths();
        match keys::forget_host(&paths.known_hosts(), address) {
            Ok(()) => self.toast_done((self.tr().toast_forgotten)(address)),
            Err(error) => self.toast_failed((self.tr().config_not_saved)(&error.to_string())),
        }
        self.refresh_machines();
    }

    /// Closes the settings and asks for a project path, starting with
    /// `location` (such as `cmdterm://box:7722/~/`).
    pub fn open_project_at(&self, location: &str) {
        self.close_settings();
        self.open_palette(Some(InputMode::Project));
        self.set_palette_location(location);
    }

    /// Opens a temporary global session in the home directory of the
    /// trusted machine at `address`, as the palette's New global session
    /// does for `cmdterm://address/~`. Its terminals run on that machine's
    /// host, so a key the machine allows only VMs gets its refusal as a
    /// notice.
    pub fn open_session_on(&self, address: &str) {
        self.close_settings();
        self.open_global_session(&format!("cmdterm://{address}/~"));
    }

    /// Where a repository can be cloned to: this machine, its VMs (built
    /// images start one on first use) and the remote machines it trusts.
    pub fn clone_targets(&self) -> Vec<CloneTarget> {
        let paths = self.remote_paths();
        let vms = vm_names(&paths);
        let mut targets = vec![
            CloneTarget::Here {
                devcontainer: false,
            },
            CloneTarget::Here { devcontainer: true },
        ];
        targets.extend(vms.into_iter().map(CloneTarget::Vm));
        for address in offered_machines(&paths) {
            targets.push(CloneTarget::Machine {
                address: address.clone(),
                devcontainer: false,
            });
            targets.push(CloneTarget::Machine {
                address: address.clone(),
                devcontainer: true,
            });
            targets.push(CloneTarget::MachineVm(address));
        }
        targets
    }

    /// Where the palette's environment dropdown can open a project or a
    /// session: this machine, its VMs, and the machines configured on the
    /// Remote machines page (desktops, servers and SSH hosts of the book).
    /// Cold: once per opening of a folder input.
    pub fn env_choices(&self) -> Vec<EnvChoice> {
        let paths = self.remote_paths();
        let mut choices = vec![EnvChoice::Here];
        choices.extend(vm_names(&paths).into_iter().map(EnvChoice::Vm));
        let book = cmdterm_remote::book::Book::load(&paths.book());
        for machine in &book.machines {
            let choice = match machine.kind {
                cmdterm_remote::book::Kind::Ssh => match machine.addresses.first() {
                    Some(destination) => EnvChoice::Ssh(destination.clone()),
                    None => continue,
                },
                _ => EnvChoice::Machine(machine.name.clone()),
            };
            if !choices.contains(&choice) {
                choices.push(choice);
            }
        }
        choices
    }

    /// Where Log in to agents can start the agents: this machine, its VMs
    /// and the hosts of the remote machines it trusts, each in its home.
    pub fn login_targets(&self) -> Vec<LoginTarget> {
        let tr = self.tr();
        let mut targets = vec![LoginTarget {
            label: tr.login_here.to_owned(),
            location: "~".to_owned(),
        }];
        for target in self.clone_targets() {
            match target {
                CloneTarget::Vm(name) => targets.push(LoginTarget {
                    label: (tr.login_in_vm)(&name),
                    location: format!("vm://{name}/~"),
                }),
                CloneTarget::Machine {
                    address,
                    devcontainer: false,
                } => targets.push(LoginTarget {
                    label: (tr.login_on)(&address),
                    location: format!("cmdterm://{address}/~"),
                }),
                _ => {}
            }
        }
        targets
    }

    // --- VPN peers ----------------------------------------------------------------

    /// Scans Tailscale, NetBird and Nebula again, on a thread. Does nothing
    /// while a scan runs.
    pub fn refresh_vpn(&self) {
        let slot = self.borrow().settings_ui.machines.vpn.clone();
        if slot.get().scanning {
            return;
        }
        let config = crate::vpn::ScanConfig {
            nebula_config: self
                .borrow()
                .settings
                .vpn
                .nebula_config
                .clone()
                .map(std::path::PathBuf::from),
        };
        slot.update(|scan| scan.scanning = true);
        self.borrow_mut().dirty.settings = true;
        let wake = self.redraw_handle();
        std::thread::spawn(move || {
            let networks = crate::vpn::scan_all(&config);
            slot.set(VpnScan {
                scanning: false,
                networks,
            });
            wake_up(&wake);
        });
    }

    /// Serves this machine on its address `ip` of a VPN, at the port of
    /// the `remote.listen` setting, so only machines on the VPN reach it.
    pub fn serve_on_vpn(&self, ip: std::net::IpAddr) {
        let port = {
            let inner = self.borrow();
            inner
                .settings
                .remote
                .listen
                .parse::<SocketAddr>()
                .map_or(cmdterm_env::REMOTE_DEFAULT_PORT, |address| address.port())
        };
        self.borrow_mut().settings.remote.listen = SocketAddr::new(ip, port).to_string();
        self.set_serving(true);
    }

    /// Fetches the key of a VPN peer's cmdterm remote server, to trust it as
    /// the Remote machines page does.
    pub fn trust_vpn_peer(&self, address: &str) {
        self.borrow_mut().settings_ui.machines.form.address = address.to_owned();
        self.probe_machine();
    }

    // --- machines that connect to this one -------------------------------------

    /// Adds the typed public key line to `authorized_keys`.
    pub fn allow_key(&self) {
        let (line, vm_only) = {
            let inner = self.borrow();
            let form = &inner.settings_ui.machines.form;
            (form.key_line.trim().to_owned(), form.vm_only)
        };
        if keys::PublicKey::parse(&line).is_none() {
            self.toast_failed(self.tr().not_a_key);
            return;
        }
        let options = keys::KeyOptions {
            storage: false,
            host: vm_only.then_some(false),
            projects: None,
            guest: false,
        };
        let line = options.prefix(&line);
        match keys::authorize(&self.remote_paths().authorized_keys(), &line) {
            Ok(()) => {
                let mut inner = self.borrow_mut();
                inner.settings_ui.machines.form.key_line.clear();
                inner.settings_ui.machines.form.vm_only = false;
                drop(inner);
                self.toast_done(self.tr().toast_key_allowed);
            }
            Err(error) => self.toast_failed((self.tr().config_not_saved)(&error.to_string())),
        }
        self.refresh_machines();
    }

    pub fn set_allow_vm_only(&self, on: bool) {
        let mut inner = self.borrow_mut();
        inner.settings_ui.machines.form.vm_only = on;
        inner.dirty.settings = true;
    }

    /// Gives `key` its own host access in `authorized_keys`, whatever
    /// `offer_host` says. Taking it away limits the key to VMs.
    pub fn set_key_host(&self, key: &PublicKey, on: bool) {
        self.edit_key_options(key, |options| options.host = Some(on));
    }

    /// Gives `key` its own answer to whether it sees this machine's
    /// projects, whatever `share_projects` says. Projects need the host, so
    /// sharing them with a key that has no host access grants it too.
    pub fn set_key_projects(&self, key: &PublicKey, on: bool) {
        let config = self.borrow().settings_ui.machines.files.config.clone();
        self.edit_key_options(key, |options| {
            options.projects = Some(on);
            if on && !config.host_for(options) {
                options.host = Some(true);
            }
        });
    }

    /// Lets `key` follow `server.json` again.
    pub fn reset_key_options(&self, key: &PublicKey) {
        self.edit_key_options(key, |options| *options = keys::KeyOptions::default());
    }

    /// Changes the options of `key` in `authorized_keys`. The server reads
    /// them on every login, so it needs no restart; logged-in sessions keep
    /// what they had.
    fn edit_key_options(&self, key: &PublicKey, edit: impl FnOnce(&mut keys::KeyOptions)) {
        let path = self.remote_paths().authorized_keys();
        let mut options = self
            .borrow()
            .settings_ui
            .machines
            .files
            .allowed
            .iter()
            .find(|entry| &entry.key == key)
            .map(|entry| entry.options)
            .unwrap_or_default();
        edit(&mut options);
        match keys::set_options(&path, key, options) {
            Ok(()) => self.toast_done(self.tr().toast_saved),
            Err(error) => self.toast_failed((self.tr().config_not_saved)(&error.to_string())),
        }
        self.refresh_machines();
    }

    /// Removes a key from `authorized_keys`. Its sessions that are logged in
    /// keep running until they end.
    /// Remove on an allowed key: the first click asks, the second removes.
    pub fn remove_allowed_clicked(&self, key: &PublicKey) {
        let id = format!("key:{}", key.fingerprint());
        let confirmed = {
            let mut inner = self.borrow_mut();
            let ui = &mut inner.settings_ui.machines;
            let confirmed = ui.forget_armed.as_deref() == Some(id.as_str());
            ui.forget_armed = (!confirmed).then_some(id);
            inner.dirty.settings = true;
            confirmed
        };
        if confirmed {
            self.remove_allowed(key);
        }
    }

    pub fn remove_allowed(&self, key: &PublicKey) {
        match keys::unauthorize(&self.remote_paths().authorized_keys(), key) {
            Ok(_) => self.toast_done(self.tr().toast_key_removed),
            Err(error) => self.toast_failed((self.tr().config_not_saved)(&error.to_string())),
        }
        self.refresh_machines();
    }

    // --- VMs -------------------------------------------------------------------

    /// Writes the Firecracker form to `server.json`. An empty field removes
    /// its setting. Without kernel, root filesystem and images the section
    /// goes, which turns VMs off.
    pub fn save_vm_settings(&self) {
        let form = self.borrow().settings_ui.machines.form.vm.clone();
        let text = |field: VmField| form.get(field as usize).map_or("", |s| s.trim());
        let mut values = Vec::new();
        for field in VmField::ALL {
            let value = text(field);
            let value = if value.is_empty() {
                None
            } else if field.numeric() {
                let Ok(number) = value.parse::<u64>() else {
                    self.toast_failed((self.tr().not_a_number)(value));
                    return;
                };
                Some(Value::from(number))
            } else {
                Some(Value::from(value))
            };
            values.push((field.key(), value));
        }
        let saved = self.edit_server_config(move |map| {
            let entry = map
                .entry("firecracker")
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(serde_json::Map::new());
            }
            let Value::Object(fc) = entry else { return };
            // Fields the form does not show, such as images, stay.
            for (key, value) in values {
                match value {
                    Some(value) => {
                        fc.insert(key.into(), value);
                    }
                    None => {
                        fc.remove(key);
                    }
                }
            }
            let images = fc
                .get("images")
                .and_then(Value::as_object)
                .is_some_and(|images| !images.is_empty());
            if !fc.contains_key("kernel") && !fc.contains_key("rootfs") && !images {
                map.remove("firecracker");
            }
        });
        if saved {
            self.toast_done(self.tr().vm_settings_saved);
        }
    }

    /// Set up or Rebuild on a ready-made image: the first press says what
    /// it downloads and builds, the second starts it.
    pub fn arm_or_build_image(&self, name: &'static str) {
        let (armed, armed_at) = {
            let ui = &self.borrow().settings_ui.machines;
            (ui.armed, ui.armed_at)
        };
        if armed == Some(name) {
            if armed_at.is_some_and(|at| at.elapsed() < ARM_SETTLE) {
                return;
            }
            self.borrow_mut().settings_ui.machines.armed = None;
            self.build_image(name);
        } else {
            let mut inner = self.borrow_mut();
            inner.settings_ui.machines.armed = Some(name);
            inner.settings_ui.machines.armed_at = Some(std::time::Instant::now());
            inner.dirty.settings = true;
        }
    }

    /// Cancel beside an armed Start: the row goes back to Set up.
    pub fn disarm_image(&self) {
        let mut inner = self.borrow_mut();
        inner.settings_ui.machines.armed = None;
        inner.dirty.settings = true;
    }

    /// Builds a ready-made image on a thread and adds it to `server.json`.
    /// The page shows each step; the full output goes to a log file.
    pub fn build_image(&self, name: &str) {
        let Some(preset) = image::preset(name) else {
            return;
        };
        let jobs = self.borrow().settings_ui.machines.jobs.clone();
        if matches!(jobs.get().get(preset.name), Some(ImageJob::Running(_))) {
            return;
        }
        let paths = self.remote_paths();
        let options = image::BuildOptions {
            engine: self.borrow().settings.container_engine.clone(),
            guest: cmdterm_env::remote_client().program.clone(),
            log: (self.borrow().dirs.logs).join(format!("vm-image-{}.log", preset.name)),
        };
        let wake = self.redraw_handle();
        let tr = self.tr();
        jobs.update(|jobs| {
            jobs.insert(preset.name, ImageJob::Running(tr.preparing.to_owned()));
        });
        self.borrow_mut()
            .settings_ui
            .machines
            .applied
            .retain(|n| *n != preset.name);
        self.borrow_mut().dirty.settings = true;
        std::thread::spawn(move || {
            let progress_jobs = jobs.clone();
            let progress_wake = wake.clone();
            let built = image::build(&paths, preset, &options, move |step| {
                progress_jobs.update(|jobs| {
                    jobs.insert(preset.name, ImageJob::Running(step.to_owned()));
                });
                wake_up(&progress_wake);
            })
            .and_then(|_| image::configure(&paths, preset));
            let job = match built {
                Ok(_) => ImageJob::Done,
                Err(error) => ImageJob::Failed(error.to_string()),
            };
            jobs.update(|jobs| {
                jobs.insert(preset.name, job);
            });
            wake_up(&wake);
        });
    }

    /// Applies finished image builds: reads `server.json` again and serves
    /// with it. Called from `poll` when a build changed.
    pub(crate) fn image_jobs_changed(&self) {
        let finished = {
            let mut inner = self.borrow_mut();
            inner.dirty.settings = true;
            let tr = inner.tr;
            let ui = &mut inner.settings_ui.machines;
            let mut finished = false;
            let mut toasts = Vec::new();
            for (name, job) in ui.jobs.get() {
                if !matches!(job, ImageJob::Running(_)) && !ui.applied.contains(&name) {
                    ui.applied.push(name);
                    finished = true;
                    toasts.push(match job {
                        ImageJob::Failed(error) => (true, (tr.toast_image_failed)(name, &error)),
                        _ => (false, (tr.toast_image_ready)(name)),
                    });
                }
            }
            for (failed, text) in toasts {
                inner.toast(failed, text);
            }
            finished
        };
        if finished {
            self.reload_server();
            self.refresh_machines();
        }
    }

    pub fn toggle_advanced_vm_settings(&self) {
        let mut inner = self.borrow_mut();
        let ui = &mut inner.settings_ui.machines;
        ui.advanced = !ui.advanced;
        if ui.advanced {
            // Show what server.json holds now, images may have changed it.
            ui.form.vm.clear();
        }
        drop(inner);
        self.refresh_machines();
    }

    /// Stops the local VM daemon and its VMs.
    pub fn stop_local_vms(&self) {
        match local::stop_vmd(&self.remote_paths()) {
            Ok(true) => self.toast_done(self.tr().vms_stopping),
            Ok(false) => {}
            Err(error) => self.toast_failed((self.tr().error)(&error.to_string())),
        }
        self.refresh_machines();
    }

    /// Deletes a stopped local VM's disk.
    pub fn delete_local_vm(&self, name: &str) {
        let config = self
            .borrow()
            .settings_ui
            .machines
            .files
            .config
            .firecracker
            .clone();
        if let Some(config) = config {
            match local::delete_local_vm(&config, name) {
                Ok(_) => self.toast_done((self.tr().toast_disk_deleted)(name)),
                Err(error) => self.toast_failed((self.tr().error)(&error.to_string())),
            }
        }
        self.refresh_machines();
    }

    /// Asks for a project path in the VM typed into the name field.
    pub fn open_new_vm(&self) {
        let name = self
            .borrow()
            .settings_ui
            .machines
            .form
            .vm_name
            .trim()
            .to_owned();
        if !cmdterm_remote::vm::valid_name(&name) {
            self.toast_failed(self.tr().bad_vm_name);
            return;
        }
        self.open_project_at(&format!("vm://{name}/~/"));
    }

    // --- containers and sandbox ------------------------------------------------

    /// `None` picks docker when the host has it, else podman.
    pub fn set_container_engine(&self, engine: Option<&str>) {
        {
            let mut inner = self.borrow_mut();
            let engine = engine.map(str::to_owned);
            if inner.settings.container_engine == engine {
                return;
            }
            inner.settings.container_engine = engine;
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    pub fn set_sandbox_network(&self, on: bool) {
        self.borrow_mut().settings.sandbox.network = on;
        self.borrow_mut().dirty.settings = true;
        self.save_settings();
        self.warn_unscoped_host_network();
    }

    pub fn set_sandbox_restrict_network(&self, on: bool) {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            inner.settings.sandbox.restrict_network = on;
            inner.update_proxies();
            inner.dirty.settings = true;
        }
        self.save_settings();
        self.warn_unscoped_host_network();
    }

    /// Sets whether local sandboxes keep the host's network. Running
    /// sandboxes keep what they started with.
    pub fn set_sandbox_host_network(&self, on: bool) {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            inner.settings.sandbox.host_network = on;
            inner.update_proxies();
            inner.dirty.settings = true;
        }
        self.save_settings();
        self.warn_unscoped_host_network();
    }

    /// Sets whether programs in sandboxes on this machine may open windows.
    /// Running sandboxes keep what they started with.
    pub fn set_sandbox_gui(&self, on: bool) {
        {
            let mut inner = self.borrow_mut();
            inner.settings.sandbox.gui = on;
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Sets whether programs in sandboxes on this machine may play sound.
    /// Running sandboxes keep what they started with.
    pub fn set_sandbox_sound(&self, on: bool) {
        {
            let mut inner = self.borrow_mut();
            inner.settings.sandbox.sound = on;
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Tells the user once per run when local bubblewrap sandboxes keep the
    /// host's network on a kernel that cannot keep them from this machine's
    /// abstract Unix sockets, X11's among them (see
    /// `cmdterm_env::landlock_scopes`).
    pub(crate) fn warn_unscoped_host_network(&self) {
        static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let shares = !crate::runtime::isolates(&self.borrow().settings.sandbox);
        if !shares
            || cmdterm_env::SandboxKind::native() != cmdterm_env::SandboxKind::Bwrap
            || cmdterm_env::landlock_scopes()
            || WARNED.swap(true, Ordering::Relaxed)
        {
            return;
        }
        self.notify(self.tr().sandbox_host_network_unscoped);
    }

    /// Sets what happens to sandbox requests that extension guard `id`
    /// matches.
    pub fn set_guard_mode(&self, id: &str, mode: cmdterm_env::GuardMode) {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            let kind = (crate::runtime::all_guards(inner.ext.sandbox_rules()).into_iter())
                .find(|guard| guard.id == id)
                .and_then(|guard| guard.kind);
            if !inner.settings.sandbox.set_guard_mode(id, kind, mode) {
                return;
            }
            inner.update_proxies();
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Sets what happens to sandbox requests on change requests of `kind`,
    /// on every forge, for guards without a mode of their own.
    pub fn set_change_request_mode(
        &self,
        kind: cmdterm_env::GuardKind,
        mode: cmdterm_env::GuardMode,
    ) {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            if inner.settings.sandbox.change_requests.get(kind) == mode {
                return;
            }
            inner.settings.sandbox.change_requests.set(kind, mode);
            inner.update_proxies();
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Sets how sandboxes reach container engines. Leaving sidecars stops
    /// the running ones.
    pub fn set_sandbox_engines(&self, engines: crate::state::EngineAccess) {
        self.close_picker();
        let left_sidecars = {
            let mut inner = self.borrow_mut();
            let before = std::mem::replace(&mut inner.settings.sandbox.engines, engines);
            // Picking passthrough is a choice the status bar need not
            // warn about.
            if engines == crate::state::EngineAccess::Passthrough {
                inner.settings.sandbox.engines_acknowledged = true;
                inner.dirty.status = true;
            }
            inner.dirty.settings = true;
            before == crate::state::EngineAccess::Sidecar && before != engines
        };
        if left_sidecars {
            self.stop_sidecars(false);
        }
        self.save_settings();
    }

    /// Keeps engine passthrough and stops the status bar's warning about it.
    pub fn acknowledge_sandbox_engines(&self) {
        {
            let mut inner = self.borrow_mut();
            inner.settings.sandbox.engines_acknowledged = true;
            inner.dirty.settings = true;
            inner.dirty.status = true;
        }
        self.save_settings();
    }

    /// Picks the engine that runs inside sidecars.
    /// Running sidecars of the other engine stop, so the next terminals start
    /// the new one.
    pub fn set_sidecar_engine(&self, engine: crate::state::SidecarEngine) {
        self.close_picker();
        let changed = {
            let mut inner = self.borrow_mut();
            inner.dirty.settings = true;
            std::mem::replace(&mut inner.settings.sandbox.sidecar.engine, engine) != engine
        };
        if changed {
            self.stop_sidecars(false);
        }
        self.save_settings();
    }

    /// Sets the percent of the machine's memory each sandboxed terminal may
    /// hold, for terminals started from now on. Saves only when the value
    /// changed, so dragging the slider does not write on every move.
    pub fn set_sandbox_memory_percent(&self, percent: u8) {
        let percent = percent.clamp(SANDBOX_MEMORY_MIN, 100);
        {
            let mut inner = self.borrow_mut();
            if inner.settings.sandbox.memory_percent == percent {
                return;
            }
            inner.settings.sandbox.memory_percent = percent;
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    pub fn set_sandbox_intercept_tls(&self, on: bool) {
        self.borrow_mut().settings.sandbox.intercept_tls = on;
        self.borrow_mut().dirty.settings = true;
        self.save_settings();
    }

    /// Adds the typed host to the sandbox's allowed hosts.
    pub fn add_sandbox_host(&self) {
        {
            let mut inner = self.borrow_mut();
            let host = inner
                .settings_ui
                .machines
                .form
                .sandbox_host
                .trim()
                .to_owned();
            if host.is_empty() {
                return;
            }
            if !cmdterm_env::valid_host_pattern(&host) {
                drop(inner);
                self.toast_failed(self.tr().bad_host);
                return;
            }
            let hosts = &mut inner.settings.sandbox.allowed_hosts;
            if !hosts.contains(&host) {
                hosts.push(host.clone());
            }
            let inner = &mut *inner;
            inner.update_proxies();
            inner.settings_ui.machines.form.sandbox_host.clear();
            inner.dirty.settings = true;
            inner.toast(false, (inner.tr.toast_host_added)(&host));
        }
        self.save_settings();
    }

    /// Opens or closes a group of hosts on the Hosts page.
    pub fn toggle_host_group(&self, group: usize) {
        let mut inner = self.borrow_mut();
        let flipped = &mut inner.settings_ui.machines.form.flipped_host_groups;
        match flipped.iter().position(|&g| g == group) {
            Some(at) => {
                flipped.swap_remove(at);
            }
            None => flipped.push(group),
        }
        inner.dirty.settings = true;
    }

    pub fn remove_sandbox_host(&self, host: &str) {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            inner.settings.sandbox.allowed_hosts.retain(|h| h != host);
            inner.update_proxies();
            inner.settings_ui.machines.form.removed_host = Some(host.to_owned());
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Puts the host removed last back in the allowed hosts.
    pub fn undo_remove_sandbox_host(&self) {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            let Some(host) = inner.settings_ui.machines.form.removed_host.take() else {
                return;
            };
            if !inner.settings.sandbox.allowed_hosts.contains(&host) {
                inner.settings.sandbox.allowed_hosts.push(host);
            }
            inner.update_proxies();
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Adds the typed path to the sandbox's writable or hidden list.
    pub fn add_sandbox_path(&self, writable: bool) {
        {
            let mut inner = self.borrow_mut();
            let path = inner
                .settings_ui
                .machines
                .form
                .sandbox_path
                .trim()
                .to_owned();
            if path.is_empty() {
                return;
            }
            let sandbox = &mut inner.settings.sandbox;
            let list = if writable {
                &mut sandbox.writable
            } else {
                &mut sandbox.hidden
            };
            if !list.contains(&path) {
                list.push(path.clone());
            }
            inner.settings_ui.machines.form.sandbox_path.clear();
            inner.dirty.settings = true;
            let added = (inner.tr.toast_path_added)(&path);
            inner.toast(false, added);
        }
        self.save_settings();
    }

    pub fn remove_sandbox_path(&self, writable: bool, path: &str) {
        {
            let mut inner = self.borrow_mut();
            let sandbox = &mut inner.settings.sandbox;
            let list = if writable {
                &mut sandbox.writable
            } else {
                &mut sandbox.hidden
            };
            list.retain(|p| p != path);
            inner.dirty.settings = true;
        }
        self.save_settings();
    }

    /// Adds the typed compute environment to project `project`, or to the
    /// settings for `None`. One of the same name there is replaced.
    pub fn add_compute_env(&self, project: Option<u64>) {
        let added = {
            let mut inner = self.borrow_mut();
            let tr = inner.tr;
            let form = &inner.settings_ui.machines.form;
            let name = form.compute_name.trim().to_owned();
            let location = form.compute_location.trim().to_owned();
            // The desktop that owns the project may have an extension for a
            // scheme that is unknown here.
            let owned = (project.and_then(|id| inner.state.project(id))).is_some_and(|p| p.owned());
            let theirs = owned && location.contains("://") && !location.contains(char::is_control);
            let problem = if !crate::state::valid_compute_name(&name) {
                Some(tr.compute_invalid_name)
            } else if !theirs && crate::workspace::parse_location(&location).is_none() {
                Some(tr.compute_invalid_location)
            } else {
                None
            };
            if let Some(problem) = problem {
                inner.settings_ui.machines.form.compute_error = Some(problem.to_owned());
                inner.dirty.settings = true;
                return;
            }
            crate::state::ComputeEnv {
                name,
                location,
                shell: None,
            }
        };
        if self.put_compute_env(project, added) {
            let mut inner = self.borrow_mut();
            let form = &mut inner.settings_ui.machines.form;
            form.compute_name.clear();
            form.compute_location.clear();
        }
    }

    /// Puts `entry` on the list of project `project`, or of the settings for
    /// `None`, in place of one of the same name, and saves it. Returns
    /// whether that list exists.
    fn put_compute_env(&self, project: Option<u64>, entry: crate::state::ComputeEnv) -> bool {
        {
            let mut inner = self.borrow_mut();
            let text = (inner.tr.compute_added)(&entry.name);
            let list = match project {
                Some(id) => match inner.state.project_mut(id) {
                    Some(project) => &mut project.compute,
                    None => return false,
                },
                None => &mut inner.settings.compute,
            };
            match list.iter_mut().find(|known| known.name == entry.name) {
                Some(known) => *known = entry,
                None => list.push(entry),
            }
            inner.settings_ui.machines.form.compute_error = None;
            inner.dirty.settings = true;
            inner.toast(false, text);
        }
        self.compute_changed(project);
        true
    }

    /// The machines the user has that are no compute environment of project
    /// `project` or the settings yet: VMs, the Remote machines page's and
    /// the hosts of `~/.ssh/config`. None for a project another desktop
    /// owns: that one connects, and it need not know this one's machines.
    /// Cold: reads small files.
    pub fn compute_choices(&self, project: Option<u64>) -> Vec<EnvChoice> {
        let owned =
            project.is_some_and(|id| (self.borrow().state.project(id)).is_some_and(|p| p.owned()));
        if owned {
            return Vec::new();
        }
        let mut choices = self.env_choices();
        for host in user_ssh_hosts() {
            let choice = EnvChoice::Ssh(host);
            if !choices.contains(&choice) {
                choices.push(choice);
            }
        }
        let env_of =
            |location: &str| crate::workspace::parse_location(location).map(|(env, _)| env);
        let added: Vec<_> = (self.compute_in_reach(project).iter())
            .filter_map(|entry| env_of(&entry.location))
            .collect();
        choices.retain(|choice| {
            *choice != EnvChoice::Here
                && env_of(&choice.location("~"))
                    .is_some_and(|env| !env.is_local() && !added.contains(&env))
        });
        choices
    }

    /// The compute environments of the settings, and those of project
    /// `project`.
    fn compute_in_reach(&self, project: Option<u64>) -> Vec<crate::state::ComputeEnv> {
        let inner = self.borrow();
        let own = project.and_then(|id| inner.state.project(id));
        let own = own.map_or(&[][..], |project| &project.compute);
        [&inner.settings.compute[..], own].concat()
    }

    /// Adds a machine of [`Self::compute_choices`] as a compute environment
    /// that starts in its home, under its own name, with a number after it
    /// when another one has that name.
    pub fn add_compute_choice(&self, project: Option<u64>, choice: &EnvChoice) {
        self.close_picker();
        let name = match choice {
            EnvChoice::Here => return,
            EnvChoice::Vm(name) | EnvChoice::Machine(name) => {
                cmdterm_remote::book::clean_name(name)
            }
            EnvChoice::Ssh(destination) => crate::pairing::ssh_name(destination),
        };
        let name = match name.trim_start_matches('_') {
            "" => "machine",
            name => name,
        };
        let taken = self.compute_in_reach(project);
        let free = |name: &String| taken.iter().all(|entry| entry.name != *name);
        let name = std::iter::once(name.to_owned())
            .chain((2..).map(|n| format!("{}-{n}", &name[..name.len().min(56)])))
            .find(free)
            .unwrap_or_default();
        let entry = crate::state::ComputeEnv {
            name,
            location: choice.location("~"),
            shell: None,
        };
        self.put_compute_env(project, entry);
    }

    /// Removes compute environment `name` from project `project`, or from
    /// the settings for `None`.
    pub fn remove_compute_env(&self, project: Option<u64>, name: &str) {
        {
            let mut inner = self.borrow_mut();
            let list = match project {
                Some(id) => match inner.state.project_mut(id) {
                    Some(project) => &mut project.compute,
                    None => return,
                },
                None => &mut inner.settings.compute,
            };
            list.retain(|known| known.name != name);
            inner.dirty.settings = true;
            let text = (inner.tr.compute_removed)(name);
            inner.toast(false, text);
        }
        self.compute_changed(project);
    }

    /// Saves a changed list of compute environments and hands it to the
    /// control socket.
    fn compute_changed(&self, project: Option<u64>) {
        if project.is_some() {
            self.save();
            self.borrow().publish_compute();
        } else {
            self.save_settings();
        }
    }

    /// Adds or updates the typed environment variable on the active project.
    pub fn add_project_env_var(&self) {
        let (id, name, value) = {
            let mut inner = self.borrow_mut();
            let tr = inner.tr;
            let Some(id) = inner.state.active_project else {
                return;
            };
            let name = inner
                .settings_ui
                .machines
                .form
                .project_env_name
                .trim()
                .to_owned();
            if !crate::project_env::valid_var_name(&name) {
                inner.settings_ui.machines.form.project_env_error =
                    Some(tr.project_env_invalid_name.to_owned());
                inner.dirty.settings = true;
                return;
            }
            let value = std::mem::take(&mut inner.settings_ui.machines.form.project_env_value);
            if value.contains('\0') {
                inner.settings_ui.machines.form.project_env_error =
                    Some(tr.project_env_invalid_value.to_owned());
                inner.dirty.settings = true;
                return;
            }
            inner.settings_ui.machines.form.project_env_name.clear();
            inner.settings_ui.machines.form.project_env_error = None;
            (id, name, value)
        };
        self.set_project_env_var(id, &name, &value);
    }

    /// Adds the typed folder to the active project's writable or read-only
    /// sandbox folders.
    pub fn add_project_sandbox_path(&self, writable: bool) {
        {
            let mut inner = self.borrow_mut();
            let path = inner
                .settings_ui
                .machines
                .form
                .project_path
                .trim()
                .to_owned();
            let Some(id) = inner.state.active_project else {
                return;
            };
            let network = inner.settings.sandbox.network;
            let tr = inner.tr;
            let Some(project) = inner.state.project_mut(id).filter(|_| !path.is_empty()) else {
                return;
            };
            let refused = match folder_use(&project.env, &path, network) {
                FolderUse::NotAbsolute => Some(tr.project_path_not_absolute),
                FolderUse::AbsoluteOnly => Some(tr.project_path_absolute_only),
                FolderUse::Applies | FolderUse::NeedsNetwork => None,
            };
            if let Some(error) = refused {
                inner.settings_ui.machines.form.project_path_error = Some(error.to_owned());
                inner.dirty.settings = true;
                return;
            }
            let list = project.sandbox.list_mut(writable);
            if !list.contains(&path) {
                list.push(path.clone());
            }
            inner.settings_ui.machines.form.project_path.clear();
            inner.settings_ui.machines.form.project_path_error = None;
            inner.dirty.settings = true;
            let added = (inner.tr.toast_path_added)(&path);
            inner.toast(false, added);
        }
        self.save();
    }

    pub fn remove_project_sandbox_path(&self, writable: bool, path: &str) {
        {
            let mut inner = self.borrow_mut();
            let Some(id) = inner.state.active_project else {
                return;
            };
            let Some(project) = inner.state.project_mut(id) else {
                return;
            };
            project.sandbox.list_mut(writable).retain(|p| p != path);
            inner.dirty.settings = true;
        }
        self.save();
    }

    /// Picks whether programs in the sandboxes of project `id` may open
    /// windows from the Project page's dropdown, `None` for the setting,
    /// and closes it.
    pub fn pick_project_gui(&self, id: u64, gui: Option<bool>) {
        self.close_picker();
        {
            let mut inner = self.borrow_mut();
            let Some(project) = inner.state.project_mut(id) else {
                return;
            };
            if project.sandbox.gui == gui {
                return;
            }
            project.sandbox.gui = gui;
            inner.dirty.settings = true;
        }
        self.save();
    }

    /// Picks whether programs in the sandboxes of project `id` may play
    /// sound from the Project page's dropdown, `None` for the setting, and
    /// closes it.
    pub fn pick_project_sound(&self, id: u64, sound: Option<bool>) {
        self.close_picker();
        {
            let mut inner = self.borrow_mut();
            let Some(project) = inner.state.project_mut(id) else {
                return;
            };
            if project.sandbox.sound == sound {
                return;
            }
            project.sandbox.sound = sound;
            inner.dirty.settings = true;
        }
        self.save();
    }

    /// Picks whether programs in the sandboxes of project `id` may start
    /// containers and virtual machines from the Project page's dropdown,
    /// and closes it. Forbidding them stops the project's engine sidecar.
    pub fn pick_project_nested(&self, id: u64, nested: bool) {
        self.close_picker();
        {
            let mut inner = self.borrow_mut();
            let Some(project) = inner.state.project_mut(id) else {
                return;
            };
            if project.sandbox.nested == nested {
                return;
            }
            project.sandbox.nested = nested;
            inner.dirty.settings = true;
        }
        if !nested {
            self.stop_sidecar_of(id);
        }
        self.save();
    }

    /// Keeps the reference branch typed for project `id`.
    pub fn set_project_base_draft(&self, id: u64, typed: &str) {
        self.borrow_mut().settings_ui.machines.form.project_base = Some((id, typed.to_owned()));
    }

    /// Sets the reference branch typed for project `id`, if any was typed.
    pub fn apply_project_base_draft(&self, id: u64) {
        let draft = self
            .borrow_mut()
            .settings_ui
            .machines
            .form
            .project_base
            .take();
        let Some((_, typed)) = draft.filter(|(draft_id, _)| *draft_id == id) else {
            return;
        };
        self.set_project_base(id, &typed);
        let mut inner = self.borrow_mut();
        inner.dirty.settings = true;
        let base = inner.state.project(id).and_then(|p| p.base.clone());
        let done = (inner.tr.toast_project_base)(base.as_deref());
        inner.toast(false, done);
    }

    /// Whether agents in project `id` may create worktrees and start agents
    /// there without asking, as the launch dialog's "Always allow" does.
    pub fn set_project_launches(&self, id: u64, on: bool) {
        if !on {
            self.revoke_launches(id);
            return;
        }
        {
            let mut inner = self.borrow_mut();
            let Some(project) = inner.state.project_mut(id) else {
                return;
            };
            project.allows_launches = true;
            inner.dirty.settings = true;
        }
        self.save();
    }

    /// The runtime rows of the Containers page: where the active worktree's
    /// terminals run.
    /// Picks a container engine from the settings dropdown and closes it.
    pub fn pick_container_engine(&self, engine: Option<&str>) {
        self.close_picker();
        self.set_container_engine(engine);
    }

    /// Picks where worktrees the app opens for the first time run from the
    /// Sandboxing page's dropdown and closes it.
    pub fn pick_default_runtime(&self, runtime: Runtime) {
        self.close_picker();
        self.set_default_runtime(runtime);
        self.borrow_mut().dirty.settings = true;
    }

    /// Picks where the worktrees of project `id` run from the Project
    /// page's dropdown, `None` for the default, and closes it.
    pub fn pick_project_runtime(&self, id: u64, runtime: Option<Runtime>) {
        self.close_picker();
        self.set_project_runtime(id, runtime);
    }

    /// Starts the active worktree's terminals again, so they run with the
    /// sandbox settings as they are now. Their programs end.
    pub fn restart_active_terminals(&self) {
        let Some((id, path)) = self.borrow().active_key() else {
            return;
        };
        self.restart_terminals(id, &path, true);
        let mut inner = self.borrow_mut();
        inner.settings_ui.sandbox_applied = Some(inner.settings.sandbox.clone());
        inner.dirty.settings = true;
    }

    pub fn rebuild_devcontainer_from_settings(&self) {
        self.rebuild_devcontainer();
        self.borrow_mut().dirty.settings = true;
    }
}

/// The hosts typed for a secret, split at spaces and commas.
fn typed_hosts(text: &str) -> Vec<String> {
    (text.split(|c: char| c == ',' || c.is_whitespace()))
        .filter(|host| !host.is_empty())
        .map(|host| host.trim().to_ascii_lowercase())
        .collect()
}

impl Workspace {
    /// The remote project `id`, as (environment, root), when its machine
    /// is a scriptschnell-term server that keeps secrets.
    fn remote_project(&self, id: u64) -> Option<(cmdterm_env::Environment, String)> {
        let inner = self.borrow();
        let project = (inner.state.project(id)).filter(|p| !p.owner_sandboxes())?;
        crate::remote_sandbox::server_of(&project.env)?;
        Some((
            project.env.clone(),
            project.root.to_string_lossy().into_owned(),
        ))
    }

    /// Asks the server of project `id` which secrets it keeps for it.
    pub fn load_remote_secrets(&self, id: u64) {
        let Some((env, root)) = self.remote_project(id) else {
            return;
        };
        let slot = self.borrow().settings_ui.machines.secrets.clone();
        let wake = self.redraw_handle();
        slot.set(RemoteSecrets::Loading);
        self.borrow_mut().dirty.settings = true;
        std::thread::spawn(move || {
            let state = match cmdterm_remote::vault::client::list_secrets(&env, &root) {
                Ok(entries) => RemoteSecrets::Loaded {
                    project: id,
                    entries,
                },
                Err(error) => RemoteSecrets::Failed { project: id, error },
            };
            slot.set(state);
            wake_up(&wake);
        });
    }

    /// Sends the secret typed on the Project page to the server of project
    /// `id`. The value leaves the form at once; the list loads again after.
    pub fn add_remote_secret(&self, id: u64) {
        let tr = self.tr();
        let Some((env, root)) = self.remote_project(id) else {
            return;
        };
        let (name, value, var, hosts) = {
            let mut inner = self.borrow_mut();
            let form = &mut inner.settings_ui.machines.form;
            let name = form.secret_name.trim().to_owned();
            let var = form.secret_var.trim().to_owned();
            let hosts = typed_hosts(&form.secret_hosts);
            let valid = cmdterm_remote::vault::valid_name(&name)
                && !form.secret_value.is_empty()
                && (var.is_empty() || cmdterm_remote::vault::valid_var(&var))
                && !hosts.is_empty()
                && hosts
                    .iter()
                    .all(|h| h != "*" && cmdterm_env::valid_host_pattern(h));
            if !valid {
                form.secret_error = Some(tr.remote_secret_invalid.to_owned());
                inner.dirty.settings = true;
                return;
            }
            let value = std::mem::take(&mut form.secret_value);
            form.secret_name.clear();
            form.secret_var.clear();
            form.secret_hosts.clear();
            form.secret_error = None;
            inner.dirty.settings = true;
            (name, value, var, hosts)
        };
        let slot = self.borrow().settings_ui.machines.secrets.clone();
        let wake = self.redraw_handle();
        slot.set(RemoteSecrets::Loading);
        std::thread::spawn(move || {
            let var = (!var.is_empty()).then_some(var.as_str());
            let set =
                cmdterm_remote::vault::client::set_secret(&env, &root, &name, &value, &hosts, var);
            drop(value);
            let state =
                match set.and_then(|()| cmdterm_remote::vault::client::list_secrets(&env, &root)) {
                    Ok(entries) => RemoteSecrets::Loaded {
                        project: id,
                        entries,
                    },
                    Err(error) => RemoteSecrets::Failed { project: id, error },
                };
            slot.set(state);
            wake_up(&wake);
        });
    }

    /// Deletes secret `name` of project `id` on its server.
    pub fn remove_remote_secret(&self, id: u64, name: &str) {
        let Some((env, root)) = self.remote_project(id) else {
            return;
        };
        let name = name.to_owned();
        let slot = self.borrow().settings_ui.machines.secrets.clone();
        let wake = self.redraw_handle();
        slot.set(RemoteSecrets::Loading);
        self.borrow_mut().dirty.settings = true;
        std::thread::spawn(move || {
            let deleted = cmdterm_remote::vault::client::delete_secret(&env, &root, &name);
            let state = match deleted
                .and_then(|()| cmdterm_remote::vault::client::list_secrets(&env, &root))
            {
                Ok(entries) => RemoteSecrets::Loaded {
                    project: id,
                    entries,
                },
                Err(error) => RemoteSecrets::Failed { project: id, error },
            };
            slot.set(state);
            wake_up(&wake);
        });
    }

    /// Turns extension `name` on or off for sandboxes on the machine at
    /// `address`.
    pub fn set_remote_sandbox_extension(&self, address: &str, name: &str, on: bool) {
        {
            let mut inner = self.borrow_mut();
            let map = &mut inner.settings.remote.sandbox_extensions;
            let list = map.entry(address.to_owned()).or_default();
            list.retain(|n| n != name);
            if on {
                list.push(name.to_owned());
                list.sort();
            }
            if list.is_empty() {
                map.remove(address);
            }
            inner.dirty.settings = true;
        }
        self.save_settings();
    }
}

/// Whether a project folder as typed applies to a project on `env`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FolderUse {
    Applies,
    /// Neither absolute nor under `~/`, which no machine resolves.
    NotAbsolute,
    /// Under `~/` on a machine whose home the app does not know: an SSH
    /// host or a VM, see `runtime::sandbox_env`.
    AbsoluteOnly,
    /// Under `~/` on a scriptschnell-term server, which resolves it only
    /// while it runs the sandbox's proxy, so with `sandbox.network` on.
    NeedsNetwork,
}

/// How `path`, a project folder, applies on `env`; `network` is
/// `sandbox.network`. A local project expands `~/` itself, a server
/// does in its own home (`remote_sandbox::request`), and other machines
/// take absolute paths only, which start with `/` there whatever this
/// machine is.
pub(crate) fn folder_use(env: &cmdterm_env::Environment, path: &str, network: bool) -> FolderUse {
    let home = path.starts_with("~/");
    if env.is_local() {
        return if home || std::path::Path::new(path).is_absolute() {
            FolderUse::Applies
        } else {
            FolderUse::NotAbsolute
        };
    }
    match (path.starts_with('/'), home) {
        (true, _) => FolderUse::Applies,
        (false, false) => FolderUse::NotAbsolute,
        _ if crate::remote_sandbox::server_of(env).is_none() => FolderUse::AbsoluteOnly,
        _ if network => FolderUse::Applies,
        _ => FolderUse::NeedsNetwork,
    }
}

#[cfg(test)]
mod trouble_tests {
    use super::Trouble;

    #[test]
    fn remote_errors_read_as_what_fixes_them() {
        let untrusted = "scriptschnell-term-remote: box:7722: the key of box is not trusted yet \
            (SHA3-256:abc). Run `scriptschnell-term-remote trust box:7722` and compare the fingerprint";
        assert_eq!(Trouble::of(untrusted), Some(Trouble::Untrusted));
        assert_eq!(
            Trouble::of("the key of box CHANGED to SHA3-256:x. Someone may be intercepting"),
            Some(Trouble::Changed("SHA3-256:x".to_owned()))
        );
        assert_eq!(
            Trouble::of("handshake: server hello has the wrong size"),
            Some(Trouble::Offline("dropped".to_owned()))
        );
        assert_eq!(
            Trouble::of(&format!(
                "{}; try again in 42 s",
                cmdterm_remote::handshake::BUSY_MESSAGE
            )),
            Some(Trouble::Busy(42))
        );
        assert_eq!(
            Trouble::of("command exited with 255: server refused login: key not authorized\n"),
            Some(Trouble::Refused("key not authorized".to_owned()))
        );
        assert_eq!(
            Trouble::of(
                "command exited with 255: scriptschnell-term-remote: box:7722: could not connect \
                 to box:7722: Connection refused (os error 111)"
            ),
            Some(Trouble::Offline("Connection refused".to_owned()))
        );
        assert_eq!(
            Trouble::of("box:7722 did not resolve"),
            Some(Trouble::Offline("unknown host".to_owned()))
        );
        assert_eq!(Trouble::of("fatal: not a git repository"), None);
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{SettingsStore, StateStore};

    use super::*;

    fn workspace(root: &std::path::Path) -> Workspace {
        Workspace::new(
            StateStore::new(root.join("cfg/state.json")),
            SettingsStore::new(root.join("cfg/settings.json")),
            &root.join("cfg/extensions"),
        )
    }

    #[test]
    fn ssh_config_hosts_leave_out_patterns() {
        let config = "Host *\n  User me\nHost box dev.example *.internal\n\
                      host=gpu\nMatch host x\nHost !bad box\n  HostName 10.0.0.1\n";
        assert_eq!(ssh_config_hosts(config), ["box", "dev.example", "gpu"]);
    }

    #[test]
    fn project_folders_apply_where_their_machine_resolves_them() {
        use cmdterm_env::{Environment, RemoteTarget, SshTarget};
        let local = Environment::Local;
        let server = Environment::Remote(RemoteTarget::new("box"));
        let mut vm = RemoteTarget::new("box");
        vm.vm = Some("ci".into());
        let (ssh, vm) = (
            Environment::Ssh(SshTarget::new("host")),
            Environment::Remote(vm),
        );
        assert_eq!(folder_use(&local, "~/shared", false), FolderUse::Applies);
        assert_eq!(folder_use(&local, "relative", true), FolderUse::NotAbsolute);
        assert_eq!(folder_use(&server, "~/shared", true), FolderUse::Applies);
        assert_eq!(
            folder_use(&server, "~/shared", false),
            FolderUse::NeedsNetwork
        );
        assert_eq!(folder_use(&server, "/srv/data", false), FolderUse::Applies);
        assert_eq!(
            folder_use(&server, "C:\\data", true),
            FolderUse::NotAbsolute
        );
        for env in [&ssh, &vm] {
            assert_eq!(folder_use(env, "/srv/data", true), FolderUse::Applies);
            assert_eq!(folder_use(env, "~/shared", true), FolderUse::AbsoluteOnly);
        }
    }

    #[test]
    fn trusting_a_served_machine_and_forgetting_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = workspace(&dir.path().join("server"));
        let (bound, _) = server.serve("127.0.0.1:0").unwrap();
        let client = workspace(&dir.path().join("client"));
        client.refresh_machines();
        client.set_machine_text(MachineText::Address, &bound.to_string());
        client.probe_machine();
        let slot = client.borrow().settings_ui.machines.probe.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while matches!(slot.get(), Probe::Fetching(_)) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let Probe::Unknown { key, .. } = slot.get() else {
            panic!("{:?}", slot.get());
        };
        server.refresh_machines();
        assert_eq!(
            server.borrow().settings_ui.machines.files.own_key,
            Some(*key)
        );
        client.trust_probed();
        let files = client.borrow().settings_ui.machines.files.clone();
        assert_eq!(files.known_hosts.len(), 1);
        assert_eq!(files.known_hosts[0].0, bound.to_string());
        client.forget_machine(&bound.to_string());
        assert!(
            client
                .borrow()
                .settings_ui
                .machines
                .files
                .known_hosts
                .is_empty()
        );
        server.stop_serving();
        assert!(server.serving_on().is_none());
    }

    #[test]
    fn a_machine_row_opens_a_global_session_in_its_home() {
        let dir = tempfile::tempdir().unwrap();
        let ws = workspace(dir.path());
        ws.open_settings();
        // Nothing listens on port 1, so the session fails after it was asked for.
        ws.open_session_on("127.0.0.1:1");
        assert!(!ws.settings_is_open());
        assert_eq!(
            ws.borrow().pending_projects,
            ["cmdterm://127.0.0.1:1/~".to_owned()]
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !ws.borrow().pending_projects.is_empty() {
            assert!(std::time::Instant::now() < deadline);
            ws.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ws.borrow().state.projects.is_empty());
    }

    #[test]
    fn allowed_keys_and_vm_settings_round_trip_through_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let ws = workspace(dir.path());
        ws.refresh_machines();
        let line = keys::Identity::from_seed(&[5; 64])
            .public()
            .to_line("laptop");
        ws.set_machine_text(MachineText::KeyLine, &line);
        ws.set_allow_vm_only(true);
        ws.allow_key();
        let allowed = ws.borrow().settings_ui.machines.files.allowed.clone();
        assert_eq!(allowed.len(), 1);
        assert!(allowed[0].options.vm_only());
        assert_eq!(allowed[0].comment, "laptop");

        // A key's own settings beat server.json's, until reset.
        let key = allowed[0].key.clone();
        ws.set_offer_host(false);
        ws.set_share_projects(false);
        ws.set_key_projects(&key, true);
        let options = ws.borrow().settings_ui.machines.files.allowed[0].options;
        assert_eq!(
            options,
            keys::KeyOptions {
                storage: false,
                host: Some(true),
                projects: Some(true),
                guest: false,
            },
            "projects bring host access along"
        );
        let config = ws.borrow().settings_ui.machines.files.config.clone();
        assert!(config.host_for(&options) && config.projects_for(&options));
        ws.set_key_host(&key, false);
        let options = ws.borrow().settings_ui.machines.files.allowed[0].options;
        assert!(options.vm_only() && !config.projects_for(&options));
        ws.reset_key_options(&key);
        let allowed = ws.borrow().settings_ui.machines.files.allowed.clone();
        assert_eq!(allowed[0].options, keys::KeyOptions::default());
        assert_eq!(allowed[0].comment, "laptop");
        ws.remove_allowed(&allowed[0].key);
        assert!(ws.borrow().settings_ui.machines.files.allowed.is_empty());

        // Defaults until saved; saving writes the section.
        assert!(
            ws.borrow()
                .settings_ui
                .machines
                .files
                .config
                .firecracker
                .is_none()
        );
        ws.set_machine_text(MachineText::Vm(VmField::Kernel), "/k/vmlinux");
        ws.set_machine_text(MachineText::Vm(VmField::Rootfs), "/k/rootfs.ext4");
        ws.set_machine_text(MachineText::Vm(VmField::MemMib), "2048");
        ws.save_vm_settings();
        let fc = ws
            .borrow()
            .settings_ui
            .machines
            .files
            .config
            .firecracker
            .clone()
            .unwrap();
        assert_eq!(fc.mem_mib, 2048);
        assert_eq!(fc.kernel, std::path::Path::new("/k/vmlinux"));
        assert!(fc.state_dir.ends_with("cfg/remote/vms"));

        ws.set_machine_text(MachineText::Vm(VmField::Vcpus), "many");
        ws.save_vm_settings();
        assert_eq!(
            ws.borrow()
                .settings_ui
                .machines
                .files
                .config
                .firecracker
                .as_ref()
                .unwrap()
                .vcpus,
            2
        );

        ws.set_machine_text(MachineText::Vm(VmField::Vcpus), "2");
        ws.set_machine_text(MachineText::Vm(VmField::Kernel), "");
        ws.set_machine_text(MachineText::Vm(VmField::Rootfs), "");
        ws.save_vm_settings();
        assert!(
            ws.borrow()
                .settings_ui
                .machines
                .files
                .config
                .firecracker
                .is_none()
        );
    }

    /// Builds the Alpine image with podman or docker, boots a VM from it and
    /// reaches the internet from inside. Needs KVM, network access and
    /// `cargo build -p cmdterm-remote`; run with `--ignored`.
    #[test]
    #[ignore]
    fn a_ready_made_image_builds_and_boots_with_network() {
        let dir =
            tempfile::tempdir_in(std::env::var_os("TMPDIR").unwrap_or("/var/tmp".into())).unwrap();
        let remote = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("scriptschnell-term-remote");
        assert!(remote.is_file(), "build scriptschnell-term-remote first");
        cmdterm_env::set_remote_client(cmdterm_env::RemoteClient {
            program: remote,
            config_dir: Some(dir.path().join("cfg")),
        });
        let ws = workspace(dir.path());
        ws.refresh_machines();
        assert!(
            ws.borrow()
                .settings_ui
                .machines
                .files
                .missing_tools
                .is_empty()
        );
        ws.build_image("alpine");
        let jobs = ws.borrow().settings_ui.machines.jobs.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        while matches!(jobs.get().get("alpine"), Some(ImageJob::Running(_))) {
            assert!(std::time::Instant::now() < deadline, "build timed out");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        assert!(
            matches!(jobs.get()["alpine"], ImageJob::Done),
            "{:?}",
            jobs.get()
        );
        ws.poll();
        assert_eq!(ws.borrow().settings_ui.machines.files.built, ["alpine"]);

        let vm = cmdterm_env::Environment::Vm(cmdterm_env::VmTarget {
            name: "alpine-test".into(),
        });
        let out = vm
            .command("sh")
            .args(["-c", "cat /etc/alpine-release && curl -fsS -o /dev/null https://github.com && echo online"])
            .stdout()
            .unwrap();
        let out = String::from_utf8_lossy(&out);
        assert!(out.starts_with("3.22"), "{out}");
        assert!(out.contains("online"), "{out}");
        ws.refresh_machines();
        let vms = ws.borrow().settings_ui.machines.files.vms.clone();
        assert_eq!(vms[0].image.as_deref(), Some("alpine"));
        ws.stop_local_vms();
    }

    #[test]
    fn sandbox_lists_and_engine_save_to_settings() {
        let dir = tempfile::tempdir().unwrap();
        let ws = workspace(dir.path());
        ws.set_machine_text(MachineText::SandboxPath, "~/.npm");
        ws.add_sandbox_path(true);
        ws.remove_sandbox_path(false, "~/.ssh");
        ws.set_sandbox_network(false);
        ws.set_sandbox_restrict_network(false);
        ws.set_sandbox_host_network(true);
        ws.set_sandbox_gui(true);
        ws.set_sandbox_sound(true);
        ws.set_sandbox_intercept_tls(false);
        ws.set_sandbox_engines(crate::state::EngineAccess::Off);
        ws.set_machine_text(MachineText::SandboxHost, "*.example.com");
        ws.add_sandbox_host();
        ws.set_machine_text(MachineText::SandboxHost, "not a host");
        ws.add_sandbox_host();
        ws.remove_sandbox_host("github.com");
        ws.set_container_engine(Some("podman"));
        let saved = SettingsStore::new(dir.path().join("cfg/settings.json"))
            .load()
            .unwrap();
        assert!(saved.sandbox.writable.contains(&"~/.npm".to_owned()));
        assert!(!saved.sandbox.hidden.contains(&"~/.ssh".to_owned()));
        assert!(!saved.sandbox.network);
        assert!(!saved.sandbox.restrict_network);
        assert!(saved.sandbox.host_network);
        assert!(saved.sandbox.gui);
        assert!(saved.sandbox.sound);
        assert!(!saved.sandbox.intercept_tls);
        assert_eq!(saved.sandbox.engines, crate::state::EngineAccess::Off);
        let hosts = &saved.sandbox.allowed_hosts;
        assert!(hosts.contains(&"*.example.com".to_owned()));
        assert!(!hosts.contains(&"not a host".to_owned()));
        assert!(!hosts.contains(&"github.com".to_owned()));
        assert_eq!(saved.container_engine.as_deref(), Some("podman"));
    }
}
