//! The app's side of the machine book (`cmdterm_remote::book`): the
//! projects other devices of the owner add on this desktop, the sidebar
//! entries of the owner's machines, and the projects this app adds on them.
//!
//! When the app serves, its server is a desktop's: one person, and the
//! devices paired with it are theirs ([`Server::set_personal`]). A device
//! that adds a project here asks the server, which hands the request to
//! the UI thread through [`ServedProjects`]; the UI adds it like a project
//! opened here, so it shows in this sidebar as well.
//!
//! The other way round, every desktop and server in the book whose
//! projects the user wants to see is fused (`crate::fusion`), and a
//! project opened on one of them is added to its list there, so the
//! owner's other devices see it too.
//!
//! [`Server::set_personal`]: cmdterm_remote::server::Server::set_personal

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cmdterm_env::{Environment, HostedSandbox, RemoteTarget};
use cmdterm_remote::book::{Book, Kind, Machine};
use cmdterm_remote::enroll::Change;
use cmdterm_remote::projects::{self, HostedRun, ProjectConfig, ProjectHost, SharedProject};
use schnellui::RedrawSignal;

use crate::runtime::TermEnv;
use crate::state::SettingsStore;
use crate::vcs::VcsKind;
use crate::workspace::Workspace;

/// Set by the thread that compares books with the owner's desktops once
/// this one's changed.
static SYNCED: AtomicBool = AtomicBool::new(false);

/// How long adding a project on another machine may take.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the UI thread may take to look at a [`SandboxAsk`].
const TAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the sandbox of a [`SandboxAsk`] may take to be there: its
/// engine sidecar may pull an image first.
const SANDBOX_TIMEOUT: Duration = Duration::from_secs(600);

/// A change a device asked the server for, for the UI thread.
enum Request {
    Add(Box<SharedProject>),
    Remove(PathBuf),
    Configure(PathBuf, ProjectConfig),
    Sandbox(Box<SandboxAsk>),
}

/// A command another device starts in one of this app's sandboxes.
struct SandboxAsk {
    ask: HostedSandbox,
    reply: Sender<Result<HostedRun, String>>,
    /// Set once the UI thread took it.
    taken: Arc<AtomicBool>,
}

/// What the server's threads tell the UI thread. Polled per frame with
/// two atomic loads.
#[derive(Default)]
pub struct ServedProjects {
    requests: Mutex<Vec<Request>>,
    /// Asks whose sandbox waits for its engine sidecar.
    held: Mutex<Vec<SandboxAsk>>,
    pending: AtomicBool,
    joined: AtomicBool,
    state: PathBuf,
    settings: PathBuf,
    wake: Arc<OnceLock<RedrawSignal>>,
}

impl ServedProjects {
    /// Shares the projects of `state`, a `state.json`, with the settings of
    /// `settings`, a `settings.json`.
    pub fn new(state: PathBuf, settings: PathBuf, wake: Arc<OnceLock<RedrawSignal>>) -> Arc<Self> {
        Arc::new(Self {
            state,
            settings,
            wake,
            ..Self::default()
        })
    }

    fn push(&self, request: Request) {
        self.requests.lock().unwrap().push(request);
        self.pending.store(true, Ordering::SeqCst);
        self.redraw();
    }

    fn redraw(&self) {
        if let Some(signal) = self.wake.get() {
            signal.request_redraw();
        }
    }

    /// The server's callback for changes.
    pub fn changed(&self, change: Change) {
        if let Change::Joined { .. } = change {
            self.joined.store(true, Ordering::SeqCst);
            self.redraw();
        }
    }
}

/// [`ServedProjects`] as the server sees it.
pub struct AppProjects(pub Arc<ServedProjects>);

impl ProjectHost for AppProjects {
    fn list(&self) -> Vec<SharedProject> {
        let mut list = projects::list(&self.0.state);
        // Added a moment ago and not saved yet.
        for request in self.0.requests.lock().unwrap().iter() {
            if let Request::Add(project) = request
                && !list.iter().any(|p| p.root == project.root)
            {
                list.push((**project).clone());
            }
        }
        // The projects run on this machine, so its settings apply to them
        // on every device.
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        match SettingsStore::new(&self.0.settings).load() {
            Ok(settings) => {
                let mut machine = settings.shared(home.as_deref());
                // Other systems reach a Windows sandbox's shell differently.
                machine.own_sandboxes = cfg!(not(windows));
                for project in &mut list {
                    project.machine = Some(machine.clone());
                }
            }
            Err(error) => crate::logs::error(
                "remote",
                format!("could not share {}: {error}", self.0.settings.display()),
            ),
        }
        list
    }

    fn add(&self, project: SharedProject) -> Result<(), String> {
        self.0.push(Request::Add(Box::new(project)));
        Ok(())
    }

    fn remove(&self, root: &std::path::Path) -> Result<bool, String> {
        let listed = self.list().iter().any(|p| p.root == root);
        if listed {
            self.0.push(Request::Remove(root.to_path_buf()));
        }
        Ok(listed)
    }

    fn configure(&self, root: &std::path::Path, config: ProjectConfig) -> Result<bool, String> {
        let listed = self.list().iter().any(|p| p.root == root);
        if listed {
            self.0.push(Request::Configure(root.to_path_buf(), config));
        }
        Ok(listed)
    }

    fn sandbox(&self, ask: &HostedSandbox) -> Result<HostedRun, String> {
        let (reply, answer) = mpsc::channel();
        let taken = Arc::new(AtomicBool::new(false));
        self.0.push(Request::Sandbox(Box::new(SandboxAsk {
            ask: ask.clone(),
            reply,
            taken: Arc::clone(&taken),
        })));
        match answer.recv_timeout(TAKE_TIMEOUT) {
            Err(RecvTimeoutError::Timeout) if taken.load(Ordering::SeqCst) => {
                answer.recv_timeout(SANDBOX_TIMEOUT)
            }
            answer => answer,
        }
        .unwrap_or_else(|_| Err("the app on this machine did not start the sandbox".into()))
    }
}

/// The name `state.json` gives a VCS, as [`SharedProject::vcs`] carries it.
pub fn vcs_name(kind: VcsKind) -> &'static str {
    match kind {
        VcsKind::Git => "git",
        VcsKind::Mercurial => "mercurial",
        VcsKind::Jujutsu => "jujutsu",
    }
}

fn vcs_kind(name: &str) -> Option<VcsKind> {
    match name {
        "git" => Some(VcsKind::Git),
        "mercurial" => Some(VcsKind::Mercurial),
        "jujutsu" => Some(VcsKind::Jujutsu),
        _ => None,
    }
}

/// The addresses other machines can reach this one on when it serves on
/// `bound`: the bound address itself when it is a specific one, else this
/// machine's address towards the internet and its VPN addresses, each on
/// the bound port. Sends no packet: connecting a UDP socket only picks the
/// route.
pub fn reachable_addresses(bound: std::net::SocketAddr, vpn: &[std::net::IpAddr]) -> Vec<String> {
    let port = bound.port();
    let mut ips = Vec::new();
    if !bound.ip().is_unspecified() {
        ips.push(bound.ip());
    } else {
        for probe in ["192.0.2.1:9", "[2001:db8::1]:9"] {
            let local = if probe.starts_with('[') {
                "[::]:0"
            } else {
                "0.0.0.0:0"
            };
            if let Ok(socket) = std::net::UdpSocket::bind(local)
                && socket.connect(probe).is_ok()
                && let Ok(addr) = socket.local_addr()
                && !addr.ip().is_unspecified()
                && !addr.ip().is_loopback()
            {
                ips.push(addr.ip());
            }
        }
        ips.extend(vpn.iter().copied());
    }
    let mut out: Vec<String> = Vec::new();
    for ip in ips {
        let address = std::net::SocketAddr::new(ip, port).to_string();
        if !out.contains(&address) {
            out.push(address);
        }
    }
    out
}

impl Workspace {
    /// The book of machines, read fresh. Cold.
    pub fn book(&self) -> Book {
        Book::load(&self.remote_paths().book())
    }

    /// Handles what devices asked the served desktop for. Two atomic
    /// loads when nothing happened, so it is called per poll.
    pub(crate) fn apply_served(&self) {
        if SYNCED.swap(false, Ordering::SeqCst) {
            self.refresh_fused_machines();
            self.borrow_mut().dirty.settings = true;
        }
        let Some(served) = self.borrow().serving.as_ref().map(|s| s.projects.clone()) else {
            return;
        };
        if served.joined.swap(false, Ordering::SeqCst) {
            self.refresh_fused_machines();
            self.borrow_mut().dirty.settings = true;
        }
        if !served.pending.swap(false, Ordering::SeqCst) {
            return;
        }
        let requests = std::mem::take(&mut *served.requests.lock().unwrap());
        let mut changed = false;
        for request in requests {
            match request {
                Request::Add(project) => {
                    let Some(vcs) = vcs_kind(&project.vcs) else {
                        continue;
                    };
                    let mut inner = self.borrow_mut();
                    let known = (inner.state.projects.iter()).any(|p| {
                        !p.is_global() && p.env == Environment::Local && p.root == project.root
                    });
                    if !known {
                        inner.state.add_project(
                            project.name,
                            Environment::Local,
                            project.root,
                            vcs,
                            None,
                        );
                        changed = true;
                    }
                }
                Request::Remove(root) => {
                    let id = (self.borrow().state.projects.iter())
                        .find(|p| !p.is_global() && p.env == Environment::Local && p.root == root)
                        .map(|p| p.id);
                    if let Some(id) = id {
                        self.drop_project(id);
                        changed = true;
                    }
                }
                Request::Configure(root, config) => {
                    let id = (self.borrow().state.projects.iter())
                        .find(|p| !p.is_global() && p.env == Environment::Local && p.root == root)
                        .map(|p| p.id);
                    if let Some(id) = id {
                        self.take_project_config(id, &config, false);
                        changed = true;
                    }
                }
                Request::Sandbox(ask) => self.start_hosted(&served, *ask),
            }
        }
        if changed {
            self.borrow_mut().tasks.look_again();
            self.borrow_mut().dirty.sidebar = true;
            self.save();
        }
    }

    /// Answers `ask` with the sandbox a terminal opened here would get, or
    /// keeps it until the sandbox's engine sidecar runs.
    fn start_hosted(&self, served: &ServedProjects, ask: SandboxAsk) {
        ask.taken.store(true, Ordering::SeqCst);
        let (root, worktree) = (&ask.ask.project, &ask.ask.worktree);
        let id = self.shared_project(root);
        let run = match id {
            None => Err(format!("{} is not shared here", root.display())),
            Some(_) if !worktree.is_dir() => {
                Err(format!("there is no worktree at {}", worktree.display()))
            }
            Some(id) => {
                let mut inner = self.borrow_mut();
                match inner.hosted_env(id, worktree) {
                    Some(TermEnv::Ready(mut env)) => {
                        // As every terminal here, see `AgentSync::own_copies`.
                        let copies = match &mut env {
                            Environment::Sandbox(target) => {
                                (inner.runtimes.agent_sync).own_copies(&mut target.policy.synced)
                            }
                            _ => None,
                        };
                        let approvals = Arc::clone(&inner.runtimes.approvals);
                        Ok(HostedRun {
                            env,
                            keep: copies.map(|copies| Box::new(copies) as _),
                            questions: Some((approvals, id.to_string())),
                        })
                    }
                    Some(TermEnv::Waiting(_)) => {
                        served.held.lock().unwrap().push(ask);
                        return;
                    }
                    None => Err(format!("{} is not on this machine", root.display())),
                }
            }
        };
        // Whoever asked may have given up.
        let _ = ask.reply.send(run);
    }

    /// Looks again at the commands that wait for the engine sidecar of
    /// project `id`, which runs now or failed with `error`.
    pub(crate) fn retry_hosted(&self, id: u64, error: Option<String>) {
        let Some(served) = self.borrow().serving.as_ref().map(|s| s.projects.clone()) else {
            return;
        };
        let held = std::mem::take(&mut *served.held.lock().unwrap());
        for ask in held {
            match &error {
                Some(error) if self.shared_project(&ask.ask.project) == Some(id) => {
                    let _ = ask.reply.send(Err(error.clone()));
                }
                _ => self.start_hosted(&served, ask),
            }
        }
    }

    /// The local project at `root`.
    fn shared_project(&self, root: &std::path::Path) -> Option<u64> {
        (self.borrow().state.projects.iter())
            .find(|p| !p.is_global() && p.env == Environment::Local && p.root == root)
            .map(|p| p.id)
    }

    /// Shows the projects of every machine in the book that the user wants
    /// to see, and stops showing the others; then asks the owner's desktops
    /// for desktops paired with them meanwhile. Cold: on start, after
    /// pairing and after the book changes.
    pub fn refresh_fused_machines(&self) {
        let book = self.book();
        let mut changed = false;
        for machine in book.machines.iter().filter(|m| m.kind != Kind::Ssh) {
            // A machine may be fused under an address from before the book.
            let fused: Vec<String> = (self.borrow().settings.remote.fused.iter())
                .filter(|f| {
                    book.resolve(&f.address)
                        .is_some_and(|m| m.name == machine.name)
                })
                .map(|f| f.address.clone())
                .collect();
            if machine.projects && fused.is_empty() {
                changed = true;
                self.set_fused_quietly(&RemoteTarget::new(&machine.name).address, true);
            } else if !machine.projects {
                for address in fused {
                    changed = true;
                    self.set_fused_quietly(&address, false);
                }
            }
        }
        // Machines that left the book leave the sidebar too. All fused ones
        // were in it once: `migrate_book` put the older ones there.
        let gone: Vec<String> = (self.borrow().settings.remote.fused.iter())
            .map(|f| f.address.clone())
            .filter(|address| book.migrated && book.resolve(address).is_none())
            .collect();
        for address in gone {
            changed = true;
            self.set_fused_quietly(&address, false);
        }
        if changed {
            self.fuse_from_settings();
        }
        let desktops: Vec<String> = (book.machines.iter())
            .filter(|m| m.kind == Kind::Desktop)
            .map(|m| m.name.clone())
            .collect();
        if desktops.is_empty() || cfg!(test) {
            return;
        }
        let paths = self.remote_paths();
        let wake = self.redraw_handle();
        std::thread::spawn(move || {
            let mut changed = false;
            for name in desktops {
                changed |= cmdterm_remote::enroll::sync_machines(&paths, &name).unwrap_or(false);
            }
            if changed {
                SYNCED.store(true, Ordering::SeqCst);
                if let Some(signal) = wake.get() {
                    signal.request_redraw();
                }
            }
        });
    }

    /// Puts a machine trusted by its key alone into the book, so it is
    /// offered like the ones that were paired. Its projects stay out of the
    /// sidebar until its switch is on.
    pub(crate) fn book_trusted(&self, address: &str, key: &cmdterm_remote::keys::PublicKey) {
        let path = self.remote_paths().book();
        let mut book = Book::load(&path);
        let host = address.rsplit_once(':').map_or(address, |(h, _)| h);
        let kind = book.by_key(key).map_or(Kind::Server, |m| m.kind);
        book.upsert(Machine {
            name: host.trim_matches(['[', ']']).to_owned(),
            kind,
            key: key.to_line(""),
            addresses: vec![address.to_owned()],
            projects: false,
            ..Machine::default()
        });
        if let Err(error) = book.save(&path) {
            crate::logs::error(
                "remote",
                format!("could not write {}: {error}", path.display()),
            );
        }
    }

    /// Adds a project opened on a machine of the book to that machine's
    /// list, so the owner's other devices show it too. Runs on a thread;
    /// a machine that does not take it keeps it in this sidebar only.
    pub(crate) fn register_remote_project(
        &self,
        env: &Environment,
        name: &str,
        root: &std::path::Path,
        vcs: VcsKind,
    ) {
        let Environment::Remote(target) = env else {
            return;
        };
        if target.vm.is_some() || self.book().resolve(&target.address).is_none() || cfg!(test) {
            return;
        }
        let env = env.clone();
        let project = SharedProject {
            name: name.to_owned(),
            root: root.to_path_buf(),
            vcs: vcs_name(vcs).to_owned(),
            config: None,
            machine: None,
        };
        std::thread::spawn(move || {
            if let Err(error) = projects::add(&env, &project, REGISTER_TIMEOUT) {
                crate::logs::info(
                    "remote",
                    format!(
                        "{} did not list {}: {error}",
                        env.label(),
                        project.root.display()
                    ),
                );
            }
        });
    }

    /// Puts the trusted machines of `known_hosts` and the SSH hosts of
    /// projects into the book once, so the environments of the project
    /// prompt, which come from the book now, keep offering them.
    pub fn migrate_book(&self) {
        let paths = self.remote_paths();
        let path = paths.book();
        let mut book = Book::load(&path);
        if book.migrated {
            return;
        }
        book.migrated = true;
        for (address, key) in
            cmdterm_remote::keys::known_hosts_list(&paths.known_hosts()).unwrap_or_default()
        {
            // One paired on the command line before the app ran is there.
            if book
                .resolve(&address)
                .is_some_and(|m| m.public_key().as_ref() == Some(&key))
            {
                continue;
            }
            let host = address
                .rsplit_once(':')
                .map_or(address.as_str(), |(h, _)| h);
            let kind = book.by_key(&key).map_or(Kind::Server, |m| m.kind);
            book.upsert(Machine {
                name: host.trim_matches(['[', ']']).to_owned(),
                kind,
                key: key.to_line(""),
                addresses: vec![address.clone()],
                projects: false,
                ..Machine::default()
            });
        }
        let fused: Vec<String> = (self.borrow().settings.remote.fused.iter())
            .filter_map(|f| book.resolve(&f.address).map(|m| m.name.clone()))
            .collect();
        for machine in &mut book.machines {
            machine.projects |= fused.contains(&machine.name);
        }
        let ssh: Vec<String> = (self.borrow().state.projects.iter())
            .filter_map(|project| match &project.env {
                Environment::Ssh(target) => Some(match target.port {
                    Some(port) => format!("{}:{port}", target.destination),
                    None => target.destination.clone(),
                }),
                _ => None,
            })
            .collect();
        for destination in ssh {
            if book
                .machines
                .iter()
                .any(|m| m.kind == Kind::Ssh && m.addresses.first() == Some(&destination))
            {
                continue;
            }
            let host = destination
                .rsplit_once('@')
                .map_or(destination.as_str(), |(_, h)| h);
            book.upsert(Machine {
                name: host.split(':').next().unwrap_or(host).to_owned(),
                kind: Kind::Ssh,
                addresses: vec![destination.clone()],
                projects: false,
                ..Machine::default()
            });
        }
        if let Err(error) = book.save(&path) {
            crate::logs::error(
                "remote",
                format!("could not write {}: {error}", path.display()),
            );
        }
    }
}
