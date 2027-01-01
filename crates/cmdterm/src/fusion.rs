//! Fused remote machines: the sidebar shows the projects a trusted remote
//! machine shares next to this machine's own, so switching to a worktree
//! over there is the same as switching to one here.
//!
//! `remote.fused` in `settings.json` lists the machines. A worker thread asks
//! each one for its projects (`cmdterm_remote::projects`) at startup, when
//! the list changes, and every [`REFRESH`] after that. The UI thread adds the
//! projects it has not seen as ordinary remote projects marked
//! [`Project::fused`], and removes fused ones the machine stopped listing.
//! They are saved like any other project, so they are back on the next start
//! before the machine answers, and stay while it is unreachable.
//!
//! Laptops lose their network for hours, and wake up on another one. So an
//! ask that gets no answer within [`ASK_TIMEOUT`] is given up, a machine that
//! did not answer is asked again after [`RETRY`], doubling up to [`REFRESH`],
//! and every machine is asked at once when this one wakes from sleep.
//!
//! A project's settings live with the project ([`ProjectConfig`]): the answer
//! carries them, a change here goes to the machine at once, and a change
//! made on another device arrives with the next answer. Each side's settings
//! are compared with the ones both last agreed on, so an edit made while the
//! machine was away is sent once it is back. When both sides changed, the
//! machine's win.
//!
//! A desktop also sends those of its own settings that say how its projects
//! run ([`MachineSettings`]): the default runtime, Jujutsu, the container
//! engine and what sandboxes may reach. They apply to its projects here in
//! place of this machine's ([`Project::machine`]) and are only changed there.
//!
//! Such a desktop owns its projects ([`Project::owned`]): it also connects to
//! their compute environments, and keeps their variables and the requests
//! allowed or blocked for good. This machine shows them and sends changes
//! there, but uses none of them itself, and its own from before give way.
//!
//! [`Project::fused`]: crate::state::Project::fused
//! [`Project::machine`]: crate::state::Project::machine
//! [`Project::owned`]: crate::state::Project::owned

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use cmdterm_env::{Environment, RemoteTarget};
use cmdterm_remote::projects::{self, Action, Call, MachineSettings, ProjectConfig, SharedProject};
use schnellui::RedrawSignal;

use crate::ext::Event;
use crate::machines::Shared;
use crate::state::{FusedMachine, PanelSpec, Project, Runtime};
use crate::vcs::VcsKind;
use crate::workspace::{Workspace, project_storage_id};

/// How often a machine that answered is asked again.
const REFRESH: Duration = Duration::from_secs(300);

/// How long one ask may take. A connection that died while this machine
/// slept can hang until TCP gives up on it.
const ASK_TIMEOUT: Duration = Duration::from_secs(45);

/// How long the worker waits before it asks a machine that did not answer
/// again. Each further miss doubles it, up to [`REFRESH`].
const RETRY: Duration = Duration::from_secs(15);

/// How often the worker compares the clocks to notice a sleep.
const TICK: Duration = Duration::from_secs(30);

/// The monotonic clock stops while this machine sleeps and the wall clock
/// does not. A gap of more than this between them is a sleep.
const SLEPT: Duration = Duration::from_secs(60);

/// What one machine answered last.
#[derive(Clone, Debug)]
pub struct Listing {
    pub address: String,
    pub projects: Result<Vec<SharedProject>, String>,
}

/// The worker that asks fused machines for their projects.
#[derive(Default)]
pub struct Fusion {
    /// The addresses the worker asks, read before each round.
    machines: Arc<Mutex<Vec<String>>>,
    /// The latest answer of every fused machine.
    found: Shared<Vec<Listing>>,
    /// Asks every machine now. `None` until the first machine is fused.
    kick: Option<mpsc::Sender<()>>,
    /// Project settings on their way to their machine, by project.
    sent: std::collections::HashMap<u64, ProjectConfig>,
    /// What machines did not take, for the UI thread to say.
    problems: Arc<Mutex<Vec<String>>>,
}

/// What to do about the settings of a project after its machine answered.
#[derive(Debug, PartialEq, Eq)]
enum Sync {
    /// Both sides have the same.
    Agree,
    /// The machine's are newer.
    Take,
    /// This side's are newer.
    Send,
}

/// Compares this side's settings with the machine's, given what both last
/// agreed on.
fn compare(here: &ProjectConfig, agreed: Option<&ProjectConfig>, there: &ProjectConfig) -> Sync {
    // Before the first agreement, settings somebody made beat none.
    let none = ProjectConfig::default();
    let agreed = agreed.unwrap_or(&none);
    if here == there {
        Sync::Agree
    } else if there == agreed {
        Sync::Send
    } else {
        Sync::Take
    }
}

/// When the worker asks one machine next.
struct Due {
    address: String,
    at: Instant,
    /// Asks in a row that got no answer.
    misses: u32,
}

impl Fusion {
    /// Asks `addresses` now, starting the worker if it is not running.
    fn ask(&mut self, addresses: Vec<String>, wake: Arc<OnceLock<RedrawSignal>>) {
        let empty = addresses.is_empty();
        if let Ok(mut machines) = self.machines.lock() {
            *machines = addresses;
        }
        if let Some(kick) = &self.kick
            && kick.send(()).is_ok()
        {
            return;
        }
        if empty {
            return;
        }
        let (kick, rounds) = mpsc::channel();
        self.kick = Some(kick);
        let machines = self.machines.clone();
        let found = self.found.clone();
        let _ = std::thread::Builder::new()
            .name("cmdterm-fusion".into())
            .spawn(move || work(&machines, &found, &rounds, &wake));
    }

    /// True once after the worker brought new answers. Allocation-free,
    /// called per poll.
    pub fn changed(&self) -> bool {
        self.found.changed()
    }

    /// How many projects the machine at `address` shares, once it answered.
    fn shared(&self, address: &str) -> Option<usize> {
        (self.found.get().iter())
            .find(|listing| listing.address == address)
            .and_then(|listing| listing.projects.as_ref().ok().map(Vec::len))
    }

    /// Whether the last ask of the machine at `address` got no answer.
    fn unreachable(&self, address: &str) -> bool {
        self.found
            .get()
            .iter()
            .any(|listing| listing.address == address && listing.projects.is_err())
    }
}

/// The worker's loop: asks each machine when it is due, and all of them
/// after a kick or a sleep.
fn work(
    machines: &Mutex<Vec<String>>,
    found: &Shared<Vec<Listing>>,
    rounds: &mpsc::Receiver<()>,
    wake: &OnceLock<RedrawSignal>,
) {
    let mut due: Vec<Due> = Vec::new();
    let mut latest: Vec<Listing> = Vec::new();
    let mut everyone = true;
    loop {
        let addresses = machines.lock().map(|m| m.clone()).unwrap_or_default();
        let now = Instant::now();
        due.retain(|machine| addresses.contains(&machine.address));
        for address in &addresses {
            if !due.iter().any(|machine| &machine.address == address) {
                due.push(Due {
                    address: address.clone(),
                    at: now,
                    misses: 0,
                });
            }
        }
        if everyone {
            for machine in &mut due {
                machine.at = now;
                machine.misses = 0;
            }
        }
        let asked: Vec<String> = due
            .iter()
            .filter(|machine| machine.at <= now)
            .map(|machine| machine.address.clone())
            .collect();
        let before = latest.len();
        latest.retain(|listing| addresses.contains(&listing.address));
        if !asked.is_empty() || latest.len() != before {
            for listing in ask_all(&asked) {
                if let Some(machine) = due.iter_mut().find(|m| m.address == listing.address) {
                    let now = Instant::now();
                    if listing.projects.is_ok() {
                        machine.misses = 0;
                        machine.at = now + REFRESH;
                    } else {
                        machine.at = now + retry_after(machine.misses);
                        machine.misses = machine.misses.saturating_add(1);
                    }
                }
                match latest.iter_mut().find(|l| l.address == listing.address) {
                    Some(slot) => *slot = listing,
                    None => latest.push(listing),
                }
            }
            found.set(latest.clone());
            if let Some(signal) = wake.get() {
                signal.request_redraw();
            }
        }
        let next = due.iter().map(|machine| machine.at).min();
        let wait = next.map_or(TICK, |at| {
            at.saturating_duration_since(Instant::now()).min(TICK)
        });
        let (mono, wall) = (Instant::now(), SystemTime::now());
        everyone = match rounds.recv_timeout(wait) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Kicks that came in meanwhile are this round.
        while rounds.try_recv().is_ok() {}
        let wall = SystemTime::now().duration_since(wall).unwrap_or_default();
        everyone |= slept(wall, mono.elapsed());
    }
}

/// How long to wait before asking a machine again that missed `misses`
/// asks before this one.
fn retry_after(misses: u32) -> Duration {
    RETRY.saturating_mul(1 << misses.min(5)).min(REFRESH)
}

/// Whether this machine slept while `wall` passed on the wall clock and
/// `mono` on the monotonic one.
fn slept(wall: Duration, mono: Duration) -> bool {
    wall > mono + SLEPT
}

/// Asks every machine at once, so one that does not answer holds up no
/// other.
fn ask_all(addresses: &[String]) -> Vec<Listing> {
    std::thread::scope(|scope| {
        let asks: Vec<_> = addresses
            .iter()
            .map(|address| {
                scope.spawn(move || Listing {
                    address: address.clone(),
                    projects: projects::fetch(&environment(address), ASK_TIMEOUT)
                        .map_err(|error| error.to_string()),
                })
            })
            .collect();
        asks.into_iter().filter_map(|ask| ask.join().ok()).collect()
    })
}

/// The environment of a fused machine's projects: its host, never a VM.
fn environment(address: &str) -> Environment {
    Environment::Remote(RemoteTarget::new(address))
}

impl Workspace {
    /// Asks the fused machines in the settings for their projects. Called
    /// at startup and after the list changes.
    pub fn fuse_from_settings(&self) {
        let wake = self.redraw_handle();
        let mut inner = self.borrow_mut();
        let addresses = inner
            .settings
            .remote
            .fused
            .iter()
            .map(|machine| machine.address.clone())
            .collect();
        inner.fusion.ask(addresses, wake);
    }

    /// Whether the sidebar shows the projects of the machine at `address`.
    pub fn is_fused(&self, address: &str) -> bool {
        let address = RemoteTarget::new(address).address;
        self.borrow()
            .settings
            .remote
            .fused
            .iter()
            .any(|machine| machine.address == address)
    }

    /// Whether the machine at `address` is fused and did not answer the
    /// last time it was asked. Its projects stay in the sidebar meanwhile.
    pub fn fused_unreachable(&self, address: &str) -> bool {
        let address = RemoteTarget::new(address).address;
        self.is_fused(&address) && self.borrow().fusion.unreachable(&address)
    }

    /// How many projects the fused machine at `address` shares, once it
    /// answered; `None` while it was not asked yet or did not answer.
    pub fn fused_shared(&self, address: &str) -> Option<usize> {
        let address = RemoteTarget::new(address).address;
        if !self.is_fused(&address) {
            return None;
        }
        self.borrow().fusion.shared(&address)
    }

    /// The switch on a trusted machine's row: shows its projects in the
    /// sidebar, or takes the ones it showed away again.
    pub fn set_fused(&self, address: &str, on: bool) {
        let address = RemoteTarget::new(address).address;
        self.set_fused_quietly(&address, on);
        self.fuse_from_settings();
        let tr = self.tr();
        if on {
            self.toast_done((tr.toast_fused)(&address));
        } else {
            self.toast_done((tr.toast_unfused)(&address));
        }
        self.borrow_mut().dirty.settings = true;
    }

    /// [`Self::set_fused`] without asking the machines again or a toast.
    pub(crate) fn set_fused_quietly(&self, address: &str, on: bool) {
        let address = RemoteTarget::new(address).address;
        let gone: Vec<u64> = {
            let mut inner = self.borrow_mut();
            let fused = &mut inner.settings.remote.fused;
            if on {
                if !fused.iter().any(|machine| machine.address == address) {
                    fused.push(FusedMachine {
                        address: address.clone(),
                        hidden: Vec::new(),
                    });
                }
                Vec::new()
            } else {
                fused.retain(|machine| machine.address != address);
                let env = environment(&address);
                let mut gone = Vec::new();
                for project in &mut inner.state.projects {
                    if project.env != env {
                        continue;
                    }
                    if project.fused {
                        gone.push(project.id);
                    }
                    // Nobody asks the machine for them any more.
                    project.set_machine(None);
                }
                gone
            }
        };
        self.save_settings();
        for id in gone {
            self.drop_project(id);
        }
    }

    /// Keeps a fused project the user removes out of the sidebar, so the
    /// next answer of its machine does not bring it back.
    pub(crate) fn hide_fused(&self, id: u64) {
        let hidden = {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            let Some(project) = inner.state.project(id).filter(|p| p.fused) else {
                return;
            };
            let Environment::Remote(target) = &project.env else {
                return;
            };
            let Some(machine) = inner
                .settings
                .remote
                .fused
                .iter_mut()
                .find(|machine| machine.address == target.address)
            else {
                return;
            };
            if machine.hidden.contains(&project.root) {
                return;
            }
            machine.hidden.push(project.root.clone());
            true
        };
        if hidden {
            self.save_settings();
        }
    }

    /// Brings the sidebar in line with what the fused machines answered.
    /// A machine that did not answer keeps its projects. The shown project
    /// stays until the user leaves it, and one with terminals until they are
    /// closed: their programs run on that machine, and forgetting the
    /// project would end them.
    pub(crate) fn apply_fusion(&self) {
        let problems = std::mem::take(
            &mut *(self.borrow().fusion.problems.lock()).unwrap_or_else(|e| e.into_inner()),
        );
        for problem in problems {
            self.toast_failed(problem);
        }
        let listings = self.borrow().fusion.found.get();
        self.apply_configs(&listings);
        let mut added = Vec::new();
        let mut gone = Vec::new();
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            // The machines page tells which machines do not answer.
            inner.dirty.settings |= inner.settings_ui.open;
            let active = inner.state.active_project;
            for listing in &listings {
                let Ok(shared) = &listing.projects else {
                    continue;
                };
                // Unfused while the worker asked.
                let Some(machine) = inner
                    .settings
                    .remote
                    .fused
                    .iter()
                    .find(|machine| machine.address == listing.address)
                else {
                    continue;
                };
                let env = environment(&listing.address);
                let wanted = |root: &std::path::Path| {
                    !machine.hidden.iter().any(|hidden| hidden == root)
                        && shared.iter().any(|project| project.root == root)
                };
                for project in shared {
                    if !wanted(&project.root) {
                        continue;
                    }
                    let Some(vcs) = vcs_kind(&project.vcs) else {
                        continue;
                    };
                    let known = inner
                        .state
                        .projects
                        .iter()
                        .any(|p| !p.is_global() && p.env == env && p.root == project.root);
                    if known {
                        continue;
                    }
                    let id = inner.state.add_project(
                        project.name.clone(),
                        env.clone(),
                        project.root.clone(),
                        vcs,
                        None,
                    );
                    if let Some(new) = inner.state.project_mut(id) {
                        new.fused = true;
                        new.set_machine(checked_machine(&listing.address, project).cloned());
                        take_owned(new, project, |_| false);
                        if let Some(config) = &project.config
                            && config.check().is_ok()
                        {
                            new.set_config(config);
                            new.shared_config = Some(config.clone());
                        }
                    }
                    added.push(id);
                }
                gone.extend(
                    inner
                        .state
                        .projects
                        .iter()
                        .filter(|p| p.fused && p.env == env && Some(p.id) != active)
                        .filter(|p| !wanted(&p.root) && !has_sessions(p))
                        .map(|p| p.id),
                );
            }
        }
        for id in gone {
            self.drop_project(id);
        }
        if added.is_empty() {
            return;
        }
        for &id in &added {
            let event = {
                let inner = self.borrow();
                let Some(project) = inner.state.project(id) else {
                    continue;
                };
                Event::ProjectAdded {
                    project_id: project_storage_id(&project.name, &project.env, &project.root),
                    name: project.name.clone(),
                    root: project.root.clone(),
                    env: project.env.label().to_owned(),
                }
            };
            self.emit(&event);
            self.reread_project(id);
        }
        {
            let mut inner = self.borrow_mut();
            inner.tasks.look_again();
            inner.dirty.sidebar = true;
            inner.publish_environment();
        }
        self.save();
    }

    /// Brings the settings of projects known here in line with what their
    /// machines answered.
    fn apply_configs(&self, listings: &[Listing]) {
        let mut take = Vec::new();
        let mut agreed = false;
        let mut machines = false;
        let mut reread = Vec::new();
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            for listing in listings {
                let Ok(shared) = &listing.projects else {
                    continue;
                };
                let env = environment(&listing.address);
                for project in &mut inner.state.projects {
                    if project.is_global() || project.env != env {
                        continue;
                    }
                    let Some(listed) = shared.iter().find(|s| s.root == project.root) else {
                        continue;
                    };
                    let machine = checked_machine(&listing.address, listed);
                    if project.machine.as_ref() != machine {
                        let jj = project.uses_jj(inner.settings.jj);
                        project.set_machine(machine.cloned());
                        machines = true;
                        if project.uses_jj(inner.settings.jj) != jj {
                            reread.push(project.id);
                        }
                    }
                    let live = inner.live.get(&project.id);
                    machines |= take_owned(project, listed, |path| {
                        live.is_some_and(|worktrees| worktrees.contains_key(path))
                    });
                    let Some(there) =
                        (listed.config.as_ref()).filter(|config| config.check().is_ok())
                    else {
                        continue;
                    };
                    inner.fusion.sent.remove(&project.id);
                    let first =
                        (project.shared_config.as_ref()).is_none_or(|c| c.compute.is_none());
                    if project.owned() && there.compute.is_some() && first {
                        machines = true;
                        for entry in project.adopt(there) {
                            crate::logs::info(
                                "remote",
                                format!(
                                    "{} keeps the compute environments of {} now; the one here, \
                                     {} at {}, no longer applies",
                                    listing.address,
                                    project.root.display(),
                                    entry.name,
                                    entry.location
                                ),
                            );
                        }
                    }
                    let here = project.config();
                    match compare(&here, project.shared_config.as_ref(), there) {
                        Sync::Agree => {
                            agreed |= project.shared_config.as_ref() != Some(there);
                            project.shared_config = Some(there.clone());
                        }
                        Sync::Take => take.push((project.id, there.clone())),
                        Sync::Send => {
                            agreed |= project.shared_config.as_ref() != Some(there);
                            project.shared_config = Some(there.clone());
                            inner.fusion.sent.insert(project.id, here.clone());
                            send_config(project.env.clone(), project.root.clone(), here, None);
                        }
                    }
                }
            }
        }
        for (id, config) in &take {
            self.take_project_config(*id, config, true);
        }
        for id in reread {
            self.reread_project(id);
        }
        if machines {
            let mut inner = self.borrow_mut();
            inner.dirty.settings |= inner.settings_ui.open;
            // Sandboxes that run there get the new hosts too.
            inner.refresh_remote_sandboxes();
            inner.publish_environment();
        }
        if agreed || machines || !take.is_empty() {
            self.save();
        }
    }

    /// Gives project `id` the settings another device made. `agreed` when they
    /// come from the project's own machine. The caller saves.
    pub(crate) fn take_project_config(&self, id: u64, config: &ProjectConfig, agreed: bool) {
        let jj = {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            let Some(project) = inner.state.project_mut(id) else {
                return;
            };
            let jj = project.jj != config.jj;
            project.set_config(config);
            if agreed {
                project.shared_config = Some(config.clone());
            }
            for live in inner.live.get(&id).into_iter().flat_map(|w| w.values()) {
                for (_, panel) in &live.panels {
                    if let crate::workspace::LivePanel::Explore(explore) = panel {
                        explore.set_project_base(config.base.clone());
                    }
                }
            }
            inner.dirty.settings |= inner.settings_ui.open;
            if project.env.is_local() {
                inner.runtimes.share_always_allowed(project);
            }
            inner.publish_compute();
            jj
        };
        if jj {
            self.reread_project(id);
        }
    }

    /// Changes variable `name` of project `id` on the desktop that owns the
    /// project, with `action`. Returns whether one does. Its name is added
    /// here or, without `set`, removed at once; the desktop's next answer
    /// settles it.
    pub(crate) fn change_owner_var(
        &self,
        id: u64,
        name: &str,
        set: bool,
        action: impl FnOnce() -> Action,
    ) -> bool {
        {
            let mut inner = self.borrow_mut();
            let inner = &mut *inner;
            let tr = inner.tr;
            let Some(project) = inner.state.project_mut(id).filter(|p| p.owned()) else {
                return false;
            };
            project.owner_vars.retain(|known| known != name);
            if set {
                project.owner_vars.push(name.to_owned());
            }
            let env = project.env.clone();
            let call = Call {
                project: project.root.clone(),
                action: action(),
            };
            let text = if set {
                (tr.toast_project_env_owner)(name, env.label())
            } else {
                (tr.toast_project_env_removed)(name)
            };
            let kick = inner.fusion.kick.clone();
            let problems = inner.fusion.problems.clone();
            inner.toast(false, text);
            inner.dirty.settings = true;
            send_call(env, call, problems, kick, tr.project_env_owner_failed);
        }
        self.save();
        true
    }

    /// Sends the settings of remote projects that changed here to their
    /// machines. Called with every save: a comparison per remote project,
    /// and a thread for each that changed.
    pub(crate) fn push_project_configs(&self) {
        let mut inner = self.borrow_mut();
        let inner = &mut *inner;
        for project in &inner.state.projects {
            // Without an agreement the machine keeps no settings, or its
            // first answer is still to come and settles it.
            let Some(agreed) = &project.shared_config else {
                continue;
            };
            let here = project.config();
            if here == *agreed || inner.fusion.sent.get(&project.id) == Some(&here) {
                continue;
            }
            inner.fusion.sent.insert(project.id, here.clone());
            send_config(
                project.env.clone(),
                project.root.clone(),
                here,
                inner.fusion.kick.clone(),
            );
        }
    }

    /// Sets what the worker found, as if it had asked. For tests.
    #[cfg(test)]
    pub fn fake_fusion(&self, listings: Vec<Listing>) {
        self.borrow().fusion.found.set(listings);
    }
}

/// Sends project settings to their machine on a thread, then asks the
/// machines again through `kick`. One that does not take them now gets them
/// after its next answer.
fn send_config(
    env: Environment,
    root: std::path::PathBuf,
    config: ProjectConfig,
    kick: Option<mpsc::Sender<()>>,
) {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(
        move || match projects::configure(&env, &root, &config, ASK_TIMEOUT) {
            Ok(()) => {
                if let Some(kick) = kick {
                    let _ = kick.send(());
                }
            }
            Err(error) => crate::logs::info(
                "remote",
                format!(
                    "{} did not take the settings of {}: {error}",
                    env.label(),
                    root.display()
                ),
            ),
        },
    );
}

/// Hands `call` to the app on its machine on a thread, then asks the machines
/// again through `kick`, whose answer brings `problems` to the UI thread.
fn send_call(
    env: Environment,
    call: Call,
    problems: Arc<Mutex<Vec<String>>>,
    kick: Option<mpsc::Sender<()>>,
    failed: fn(&str, &str) -> String,
) {
    if cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        let answer = projects::call(&env, &call, ASK_TIMEOUT, &|| false);
        if let Err(error) = answer {
            let text = failed(env.label(), &error.to_string());
            crate::logs::error("remote", &text);
            problems
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(text);
        }
        if let Some(kick) = kick {
            let _ = kick.send(());
        }
    });
}

/// Takes over the names of the variables and the runtimes of worktrees that
/// the desktop which owns `project` listed with it. A worktree that is `live`
/// or has terminals there keeps its runtime until they are closed. Returns
/// whether anything changed.
fn take_owned(
    project: &mut Project,
    listed: &SharedProject,
    live: impl Fn(&std::path::Path) -> bool,
) -> bool {
    if !project.owned() {
        return false;
    }
    let mut changed = project.owner_vars != listed.vars;
    project.owner_vars.clone_from(&listed.vars);
    for (path, name) in &listed.runtimes {
        let Some(runtime) = Runtime::from_id(name) else {
            continue;
        };
        let here = project.worktrees.iter_mut().find(|w| w.path == *path);
        if project.owner_runtimes.contains(&(path.clone(), runtime))
            || live(path)
            || here.as_ref().is_some_and(|w| worktree_has_sessions(w))
        {
            continue;
        }
        if let Some(here) = here {
            here.runtime = runtime;
        }
        project.owner_runtimes.retain(|(known, _)| known != path);
        project.owner_runtimes.push((path.clone(), runtime));
        changed = true;
    }
    let before = project.owner_runtimes.len();
    (project.owner_runtimes).retain(|(path, _)| listed.runtimes.iter().any(|(p, _)| p == path));
    changed || project.owner_runtimes.len() != before
}

/// The settings the machine at `address` sent with `project`. Ones that are
/// not valid count as none.
fn checked_machine<'a>(address: &str, project: &'a SharedProject) -> Option<&'a MachineSettings> {
    let machine = project.machine.as_ref()?;
    match machine.check() {
        Ok(()) => Some(machine),
        Err(error) => {
            crate::logs::error(
                "remote",
                format!("the settings of {address} do not apply here: {error}"),
            );
            None
        }
    }
}

/// Whether terminals of `project` run in sessions on its machine.
fn has_sessions(project: &Project) -> bool {
    project.worktrees.iter().any(worktree_has_sessions)
}

fn worktree_has_sessions(worktree: &crate::state::WorktreeConfig) -> bool {
    worktree.panels.iter().any(|panel| {
        matches!(
            panel,
            PanelSpec::Terminal {
                session: Some(_),
                ..
            }
        )
    })
}

/// The VCS of a shared project, as `state.json` names it.
fn vcs_kind(name: &str) -> Option<VcsKind> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{SettingsStore, StateStore};
    use std::path::{Path, PathBuf};

    /// Nothing listens there, so the VCS worker's reads fail fast.
    const ADDRESS: &str = "127.0.0.1:1";

    fn shared(name: &str, root: &str) -> SharedProject {
        SharedProject {
            name: name.into(),
            root: PathBuf::from(root),
            vcs: "git".into(),
            config: None,
            machine: None,
            vars: Vec::new(),
            runtimes: Vec::new(),
        }
    }

    fn answer(ws: &Workspace, projects: Vec<SharedProject>) {
        ws.fake_fusion(vec![Listing {
            address: ADDRESS.into(),
            projects: Ok(projects),
        }]);
        assert!(ws.borrow().fusion.changed());
        ws.apply_fusion();
    }

    fn fused_roots(ws: &Workspace) -> Vec<PathBuf> {
        ws.borrow()
            .state
            .projects
            .iter()
            .filter(|p| p.fused)
            .map(|p| p.root.clone())
            .collect()
    }

    #[test]
    fn fused_machines_add_hide_and_drop_their_projects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = Workspace::new(
            StateStore::new(root.join("state.json")),
            SettingsStore::new(root.join("settings.json")),
            &root.join("extensions"),
        );
        ws.borrow_mut().settings.remote.fused.push(FusedMachine {
            address: ADDRESS.into(),
            hidden: Vec::new(),
        });
        assert!(ws.is_fused("127.0.0.1:1"));

        // Shared projects show as remote projects on the machine's host.
        answer(
            &ws,
            vec![shared("app", "/srv/app"), shared("lib", "/srv/lib")],
        );
        assert_eq!(
            fused_roots(&ws),
            [Path::new("/srv/app"), Path::new("/srv/lib")]
        );
        let app = ws.borrow().state.projects[0].clone();
        assert_eq!(app.env, environment(ADDRESS));
        let saved = StateStore::new(root.join("state.json")).load().unwrap();
        assert!(saved.projects.iter().all(|p| p.fused));

        // A machine that does not answer keeps its projects.
        ws.fake_fusion(vec![Listing {
            address: ADDRESS.into(),
            projects: Err("refused".into()),
        }]);
        ws.apply_fusion();
        assert_eq!(fused_roots(&ws).len(), 2);
        assert!(ws.fused_unreachable(ADDRESS));
        answer(
            &ws,
            vec![shared("app", "/srv/app"), shared("lib", "/srv/lib")],
        );
        assert!(!ws.fused_unreachable(ADDRESS));

        // Removed by the user, a project stays out of the sidebar.
        let lib = ws.borrow().state.projects[1].id;
        ws.remove_project(lib);
        answer(
            &ws,
            vec![shared("app", "/srv/app"), shared("lib", "/srv/lib")],
        );
        assert_eq!(fused_roots(&ws), [Path::new("/srv/app")]);
        let settings = SettingsStore::new(root.join("settings.json"))
            .load()
            .unwrap();
        assert_eq!(settings.remote.fused[0].hidden, [Path::new("/srv/lib")]);

        // One the machine stopped listing goes, unless it is shown or has
        // terminals there.
        let run = |session: Option<String>| {
            let mut inner = ws.borrow_mut();
            inner.state.active_project = None;
            let mut worktree = crate::state::WorktreeConfig::new("/srv/app".into());
            if let PanelSpec::Terminal { session: name, .. } = &mut worktree.panels[0] {
                *name = session;
            }
            inner.state.projects[0].worktrees = vec![worktree];
        };
        run(Some("5e55".into()));
        answer(&ws, vec![shared("new", "/srv/new")]);
        assert_eq!(
            fused_roots(&ws),
            [Path::new("/srv/app"), Path::new("/srv/new")]
        );
        run(None);
        ws.fake_fusion(Vec::new());
        answer(&ws, vec![shared("new", "/srv/new")]);
        assert_eq!(fused_roots(&ws), [Path::new("/srv/new")]);

        // A project the user added at the same place is never taken away.
        ws.borrow_mut().state.add_project(
            "mine".into(),
            environment(ADDRESS),
            "/srv/mine".into(),
            VcsKind::Git,
            None,
        );
        ws.borrow_mut().state.active_project = None;
        answer(&ws, vec![shared("mine", "/srv/mine")]);
        answer(&ws, Vec::new());
        let names: Vec<_> = ws
            .borrow()
            .state
            .projects
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(names, ["mine"]);

        // Unfusing takes the machine's projects away.
        ws.borrow_mut().state.active_project = None;
        answer(&ws, vec![shared("app", "/srv/app")]);
        ws.set_fused(ADDRESS, false);
        assert!(fused_roots(&ws).is_empty());
        assert!(!ws.is_fused(ADDRESS));
    }

    #[test]
    fn settings_follow_a_project_to_every_device() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = Workspace::new(
            StateStore::new(root.join("state.json")),
            SettingsStore::new(root.join("settings.json")),
            &root.join("extensions"),
        );
        ws.borrow_mut().settings.remote.fused.push(FusedMachine {
            address: ADDRESS.into(),
            hidden: Vec::new(),
        });
        let with = |config: &ProjectConfig| SharedProject {
            config: Some(config.clone()),
            ..shared("app", "/srv/app")
        };
        let base = |name: &str| ProjectConfig {
            base: Some(name.into()),
            ..ProjectConfig::default()
        };
        let here = || ws.borrow().state.projects[0].config();

        // A new project comes with its settings, and later changes arrive.
        let mut there = base("develop");
        there.writable = vec!["/srv/data".into()];
        there.runtime = Some("sandbox".into());
        answer(&ws, vec![with(&there)]);
        assert_eq!(here(), there);
        answer(&ws, vec![with(&base("next"))]);
        assert_eq!(here(), base("next"));

        // A change here is sent once, and an answer from before it does not
        // undo it.
        let id = ws.borrow().state.projects[0].id;
        ws.set_project_base(id, "mine");
        assert_eq!(ws.borrow().fusion.sent.get(&id), Some(&base("mine")));
        answer(&ws, vec![with(&base("next"))]);
        assert_eq!(here(), base("mine"));
        answer(&ws, vec![with(&base("mine"))]);
        assert!(ws.borrow().fusion.sent.is_empty());

        // One git would read as an option is not taken.
        answer(&ws, vec![with(&base("--output=x"))]);
        assert_eq!(here(), base("mine"));
        // An older server that keeps no settings changes none.
        answer(&ws, vec![shared("app", "/srv/app")]);
        assert_eq!(here(), base("mine"));
    }

    #[test]
    fn a_shared_project_runs_with_its_machines_settings() {
        use crate::state::{Runtime, Settings};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = Workspace::new(
            StateStore::new(root.join("state.json")),
            SettingsStore::new(root.join("settings.json")),
            &root.join("extensions"),
        );
        {
            let settings = &mut ws.borrow_mut().settings;
            settings.remote.fused.push(FusedMachine {
                address: ADDRESS.into(),
                hidden: Vec::new(),
            });
            settings.default_runtime = Runtime::Host;
            settings.container_engine = Some("docker".into());
            settings.sandbox.allowed_hosts = vec!["here.example".into()];
        }
        let mut there = Settings {
            default_runtime: Runtime::Sandbox,
            jj: true,
            ..Settings::default()
        };
        there.sandbox.allowed_hosts = vec!["there.example".into()];
        there.sandbox.writable = vec!["/home/anna/.cache/x".into(), "/srv/data".into()];
        let machine = there.shared(Some(Path::new("/home/anna")));
        assert_eq!(machine.sandbox.writable, ["~/.cache/x", "/srv/data"]);
        assert_eq!(machine.check(), Ok(()));
        let with = |machine: &MachineSettings| SharedProject {
            machine: Some(machine.clone()),
            ..shared("app", "/srv/app")
        };
        answer(&ws, vec![with(&machine)]);
        let project = || ws.borrow().state.projects[0].clone();
        let own = ws.borrow().settings.clone();
        assert_eq!(
            project().default_runtime(own.default_runtime),
            Runtime::Sandbox
        );
        assert!(project().uses_jj(false));
        let engine = own.container_engine.as_deref();
        assert_eq!(project().container_engine(engine), None);
        let request = |project: &Project| {
            let rules = crate::ext::SandboxRules::default();
            crate::remote_sandbox::request(&own.sandbox, &rules, project).unwrap()
        };
        let sent = request(&project());
        let has = |host: &str| sent.allowed_hosts.iter().any(|h| h == host);
        assert!(
            has("there.example") && !has("here.example"),
            "{:?}",
            sent.allowed_hosts
        );
        assert!(sent.home_writable.contains(&".cache/x".to_owned()));
        assert!(sent.project_writable.contains(&"/srv/data".to_owned()));

        // A change there arrives, and it is kept for the next start.
        let mut next = machine.clone();
        next.jj = false;
        next.sandbox.network = false;
        answer(&ws, vec![with(&next)]);
        assert_eq!(project().machine, Some(next.clone()));
        let saved = StateStore::new(root.join("state.json")).load().unwrap();
        assert_eq!(saved.projects[0].machine, Some(next.clone()));

        // Settings that are not valid do not apply, nor do those of a
        // machine that sends none.
        next.sandbox.pass_env = vec!["A\nB".into()];
        answer(&ws, vec![with(&next)]);
        assert_eq!(project().machine, None);
        answer(&ws, vec![with(&machine)]);
        answer(&ws, vec![shared("app", "/srv/app")]);
        assert_eq!(project().machine, None);
        assert_eq!(
            project().default_runtime(own.default_runtime),
            Runtime::Host
        );
        assert!(
            request(&project())
                .allowed_hosts
                .contains(&"here.example".to_owned())
        );
    }

    /// A desktop that keeps the settings of its projects keeps all of them:
    /// this machine shows them, sends changes and applies none itself.
    #[test]
    fn a_shared_project_belongs_to_its_machine() {
        use crate::state::{ComputeEnv, GuardEntry, Runtime};
        use cmdterm_remote::projects::{Answers, SharedCompute};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = Workspace::new(
            StateStore::new(root.join("state.json")),
            SettingsStore::new(root.join("settings.json")),
            &root.join("extensions"),
        );
        ws.borrow_mut().settings.remote.fused.push(FusedMachine {
            address: ADDRESS.into(),
            hidden: Vec::new(),
        });
        let project = || ws.borrow().state.projects[0].clone();
        let (app, wt) = (Path::new("/srv/app"), Path::new("/srv/wt"));
        let entry = |name: &str| ComputeEnv {
            name: name.into(),
            location: format!("{name}:~"),
            shell: None,
        };
        let listed = |compute: &[&str], runtime: &str| SharedProject {
            config: Some(ProjectConfig {
                compute: Some(
                    (compute.iter())
                        .map(|name| SharedCompute {
                            name: (*name).into(),
                            location: format!("{name}:~"),
                            shell: None,
                        })
                        .collect(),
                ),
                answers: Some(Answers {
                    allowed: vec![("cmdterm.git-push".into(), "there.example".into())],
                    blocked: Vec::new(),
                }),
                ..ProjectConfig::default()
            }),
            machine: Some(MachineSettings {
                own_sandboxes: true,
                own_settings: true,
                ..MachineSettings::default()
            }),
            vars: vec!["TOKEN".into()],
            runtimes: vec![(app.into(), runtime.into()), (wt.into(), "host".into())],
            ..shared("app", "/srv/app")
        };

        // What was set here before gives way, also what the machine's older
        // version had agreed to.
        answer(&ws, vec![shared("app", "/srv/app")]);
        let id = project().id;
        {
            let mut inner = ws.borrow_mut();
            let project = inner.state.project_mut(id).unwrap();
            project.shared_config = Some(ProjectConfig::default());
            project.compute = vec![entry("mine")];
            project.always_allowed = vec![GuardEntry {
                guard: "cmdterm.git-push".into(),
                host: "here.example".into(),
            }];
            project.env_vars = vec![crate::state::ProjectEnvVar {
                name: "MINE".into(),
                value: Some("1".into()),
            }];
            project.worktree_mut(app).runtime = Runtime::Sandbox;
        }
        assert!(!project().owned());
        assert_eq!(project().config(), ProjectConfig::default());
        answer(&ws, vec![listed(&["gpu"], "host")]);
        assert!(project().owned());
        assert_eq!(project().compute, [entry("gpu")]);
        assert_eq!(project().always_allowed[0].host, "there.example");
        assert!(ws.borrow().fusion.sent.is_empty());
        assert!(ws.compute_choices(Some(id)).is_empty());

        // Worktrees run where they run there.
        assert_eq!(project().worktree(app).unwrap().runtime, Runtime::Host);
        assert_eq!(project().owner_runtime(wt), Some(Runtime::Host));
        // A choice made here stays until the machine changes its own.
        let choose = |runtime| {
            let mut inner = ws.borrow_mut();
            inner.state.projects[0].worktree_mut(app).runtime = runtime;
        };
        choose(Runtime::Devcontainer);
        answer(&ws, vec![listed(&["gpu"], "host")]);
        let runtime = || project().worktree(app).unwrap().runtime;
        assert_eq!(runtime(), Runtime::Devcontainer);
        answer(&ws, vec![listed(&["gpu"], "sandbox")]);
        assert_eq!(runtime(), Runtime::Sandbox);

        // Terminals ask that machine for the variables. A change goes there.
        let asked = || {
            let mut vars = ws.borrow().worktree_env_vars(id, app);
            let ask = cmdterm_env::ProjectVars::take(&mut vars).unwrap().unwrap();
            assert!(vars.is_empty(), "{vars:?}");
            ask.names
        };
        assert_eq!(asked(), ["TOKEN"]);
        ws.set_project_env_var(id, "NEW", "secret");
        ws.remove_project_env_var(id, "TOKEN");
        assert_eq!(asked(), ["NEW"]);
        ws.borrow_mut().state.active_project = Some(id);
        ws.open_project_settings();
        let page = crate::build_app(&ws, crate::tests::VIEWPORT).a11y_json();
        for text in [
            "\"NEW\"",
            "127.0.0.1:1 keeps this list",
            "Kept on 127.0.0.1:1",
        ] {
            assert!(page.contains(text), "{text} missing");
        }
        assert!(!page.contains("\"MINE\""));
        assert_eq!(project().env_vars.len(), 1);
        let saved = std::fs::read_to_string(root.join("state.json")).unwrap();
        assert!(!saved.contains("secret"));

        // So does a change of the compute environments.
        ws.remove_compute_env(Some(id), "gpu");
        let sent = ws.borrow().fusion.sent.get(&id).cloned().unwrap();
        assert_eq!(sent.compute, Some(Vec::new()));
        answer(&ws, vec![listed(&["gpu"], "sandbox")]);
        assert!(project().compute.is_empty());
        answer(&ws, vec![listed(&["ci"], "sandbox")]);
        assert_eq!(project().compute, [entry("ci")]);

        // Without that machine's settings nothing of it applies here.
        answer(&ws, vec![shared("app", "/srv/app")]);
        assert!(!project().owned());
        assert!(project().compute.is_empty() && project().always_allowed.is_empty());
        assert_eq!(
            ws.borrow().worktree_env_vars(id, app),
            [("MINE".to_owned(), "1".to_owned())]
        );
    }

    #[test]
    fn missed_asks_back_off_and_sleeps_are_noticed() {
        let waits: Vec<_> = (0..8).map(|misses| retry_after(misses).as_secs()).collect();
        assert_eq!(waits, [15, 30, 60, 120, 240, 300, 300, 300]);
        assert_eq!(retry_after(u32::MAX), REFRESH);

        let second = Duration::from_secs(1);
        assert!(!slept(TICK, TICK));
        // Wall clock adjustments of a few seconds are no sleep.
        assert!(!slept(TICK + 5 * second, TICK));
        assert!(slept(Duration::from_secs(3600), TICK));
        // A wall clock set back is no sleep either.
        assert!(!slept(Duration::ZERO, TICK));
    }
}
