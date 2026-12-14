//! The notification center behind the bell in the rail's footer. It keeps
//! the recent status bar notices, so they can be read after they expire,
//! and what the update checks find: agent integrations an older
//! scriptschnell-term installed, newer releases of agents installed with npm,
//! mise, uv, Homebrew or winget, and newer releases of scriptschnell-term
//! itself.
//! Windows installs and AppImages install those releases, at once when
//! `auto_update` is on; other installations only tell the user.
//!
//! The checks also note which agents each environment has installed through
//! one of those package managers ([`Installs`]). The bell updates them, so
//! their terminals there get [`update_off_vars`], which turn off the agents'
//! own update checks. Agents installed otherwise, such as Claude Code's
//! native install, keep updating themselves.
//!
//! The list is shared with worker threads. Checks and updates run on their
//! own thread, since npm asks the registry and an SSH environment can take
//! seconds; the thread bumps `revision` and wakes the UI, and the next poll
//! rebuilds the rail's badge and the open overlay.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use cmdterm_env::Environment;
use cmdterm_update::{Channel, Manifest, Target, newer};
use schnellui::RedrawSignal;
use serde_json::Value;

use crate::agents::{self, Agent};

/// Notifications kept; the oldest go first.
const MAX_NOTIFICATIONS: usize = 50;
/// Wait after start before the first check, so it never slows the start.
const FIRST_CHECK: Duration = Duration::from_secs(10);
/// Time between two update checks while the app runs.
const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

/// How an agent was installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Npm,
    Mise,
    Uv,
    Brew,
    Winget,
}

impl Manager {
    pub fn name(self) -> &'static str {
        match self {
            Manager::Npm => "npm",
            Manager::Mise => "mise",
            Manager::Uv => "uv",
            Manager::Brew => "Homebrew",
            Manager::Winget => "WinGet",
        }
    }
}

/// What a notification is about. Views turn it into text in the language
/// in effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Topic {
    /// A status bar notice.
    Notice(String),
    /// A status bar notice about the remote machine at `address`, with a
    /// way to its row under Remote machines.
    Machine {
        address: String,
        text: String,
    },
    /// An agent integration that an older version installed, or that was
    /// edited since.
    IntegrationOutdated {
        agent: Agent,
        env: Environment,
    },
    /// A newer release of an installed agent. `command` installs it.
    AgentUpdate {
        agent: Agent,
        env: Environment,
        manager: Manager,
        current: String,
        latest: String,
        command: Vec<String>,
    },
    /// An update or integration install finished.
    Updated {
        agent: Agent,
        env: Environment,
    },
    /// An update or integration install failed.
    Failed {
        agent: Agent,
        env: Environment,
        error: String,
    },
    /// A newer scriptschnell-term release that this installation can
    /// install itself.
    AppUpdate {
        version: String,
    },
    /// A newer scriptschnell-term release that the user installs: a
    /// package manager, `cargo install` or a copied binary owns this one.
    AppRelease {
        version: String,
    },
    /// A scriptschnell-term release was installed; it runs after a restart.
    AppUpdated {
        version: String,
    },
    AppUpdateFailed {
        error: String,
    },
}

impl Topic {
    /// Whether `self` and `other` report on the same thing, so a newer
    /// check result replaces the older one.
    fn same_subject(&self, other: &Topic) -> bool {
        match (self, other) {
            // The newest word about a machine replaces the older ones.
            (Topic::Machine { address, .. }, Topic::Machine { address: other, .. }) => {
                address == other
            }
            (
                Topic::IntegrationOutdated { agent, env },
                Topic::IntegrationOutdated {
                    agent: other_agent,
                    env: other_env,
                },
            ) => agent == other_agent && env == other_env,
            (
                Topic::AgentUpdate {
                    agent,
                    env,
                    manager,
                    ..
                },
                Topic::AgentUpdate {
                    agent: other_agent,
                    env: other_env,
                    manager: other_manager,
                    ..
                },
            ) => agent == other_agent && env == other_env && manager == other_manager,
            (
                Topic::AppUpdate { .. } | Topic::AppRelease { .. },
                Topic::AppUpdate { .. } | Topic::AppRelease { .. },
            ) => true,
            _ => false,
        }
    }

    /// Whether a check of `env` produces this topic, so a check that no
    /// longer finds it removes it.
    fn checked_on(&self, checked: &Environment) -> bool {
        match self {
            Topic::IntegrationOutdated { env, .. } | Topic::AgentUpdate { env, .. } => {
                env == checked
            }
            _ => false,
        }
    }

    /// Whether the overlay offers an Update button for it.
    pub fn actionable(&self) -> bool {
        matches!(
            self,
            Topic::IntegrationOutdated { .. } | Topic::AgentUpdate { .. } | Topic::AppUpdate { .. }
        )
    }
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u64,
    pub topic: Topic,
    pub at: SystemTime,
    pub read: bool,
    /// Its update runs.
    pub busy: bool,
}

#[derive(Default)]
struct List {
    items: VecDeque<Notification>,
    /// Check results the user dismissed. The same result does not come
    /// back while the app runs; a newer release does.
    dismissed: Vec<Topic>,
    next_id: u64,
}

impl List {
    fn push(&mut self, topic: Topic, read: bool) {
        if self.dismissed.contains(&topic) {
            return;
        }
        if matches!(topic, Topic::Notice(_) | Topic::Machine { .. }) {
            // A repeated notice moves to the top with its new time.
            self.items.retain(|item| item.topic != topic);
        } else if self.items.iter().any(|item| item.topic == topic) {
            return;
        }
        self.items.retain(|item| !item.topic.same_subject(&topic));
        if self.items.len() == MAX_NOTIFICATIONS {
            self.items.pop_front();
        }
        self.next_id += 1;
        self.items.push_back(Notification {
            id: self.next_id,
            topic,
            at: SystemTime::now(),
            read,
            busy: false,
        });
    }
}

/// The notification list, its revision, and the update check schedule.
#[derive(Clone, Default)]
pub struct Notifications {
    list: Arc<Mutex<List>>,
    revision: Arc<AtomicU64>,
    /// The revision the UI last drew.
    shown: Arc<AtomicU64>,
    /// Set by the schedule thread when a check is due.
    due: Arc<AtomicBool>,
    checking: Arc<AtomicBool>,
    /// The app release this run installed. It runs after a restart, so
    /// later checks do not offer it again.
    installed_app: Arc<Mutex<Option<String>>>,
    installs: Arc<Mutex<Installs>>,
}

/// The agents each environment has installed through a package manager the
/// bell updates, from the last check there. A file keeps them across
/// restarts, so the terminals a start restores get [`update_off_vars`]
/// before the first check.
#[derive(Default)]
struct Installs {
    /// The agents' programs per environment.
    by_env: HashMap<Environment, Vec<String>>,
    path: Option<PathBuf>,
}

/// One environment's entry in the file of [`Installs`].
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedInstalls {
    env: Environment,
    agents: Vec<String>,
}

/// The variables that turn off `agent`'s own update check or automatic
/// update. Gemini CLI and Codex read theirs only from their settings files,
/// and extension agents name none.
pub(crate) fn update_off_vars(agent: Agent) -> &'static [(&'static str, &'static str)] {
    match agent {
        Agent::ClaudeCode => &[("DISABLE_AUTOUPDATER", "1")],
        Agent::OpenCode => &[("OPENCODE_DISABLE_AUTOUPDATE", "true")],
        Agent::Pi => &[("PI_SKIP_VERSION_CHECK", "1")],
        Agent::Copilot => &[("COPILOT_AUTO_UPDATE", "false")],
        // Qwen Code skips its check when this is "true" at every start.
        Agent::Qwen => &[("QWEN_CODE_SKIP_UPDATE_CHECK_ONCE", "true")],
        Agent::Kimi => &[("KIMI_CODE_NO_AUTO_UPDATE", "1")],
        // Vibe reads its settings from `VIBE_` variables too.
        Agent::Vibe => &[("VIBE_ENABLE_UPDATE_CHECKS", "false")],
        Agent::Antigravity => &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")],
        Agent::Codex | Agent::Gemini | Agent::Custom(_) => &[],
    }
}

/// The environment whose installs a terminal in `env` runs: a sandbox
/// runs its host's programs. A container has its own, which no check
/// looks at.
fn installs_env(env: &Environment) -> Option<&Environment> {
    match env {
        Environment::Sandbox(target) => installs_env(&target.host),
        Environment::Container(_) => None,
        other => Some(other),
    }
}

impl Notifications {
    /// Reads which agents the checks of an earlier run found installed
    /// where, from `path`, and saves later findings there.
    pub fn load_installs(&self, path: PathBuf) {
        let saved: Vec<SavedInstalls> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Ok(mut installs) = self.installs.lock() {
            installs.by_env = (saved.into_iter())
                .map(|saved| (saved.env, saved.agents))
                .collect();
            installs.path = Some(path);
        }
    }

    /// Records the agents a check found installed in `env` through a
    /// package manager, and saves them when they changed.
    fn set_installs(&self, env: &Environment, agents: &[Agent]) {
        let mut programs: Vec<String> = agents.iter().map(|a| a.program().to_owned()).collect();
        programs.sort();
        programs.dedup();
        let Ok(mut installs) = self.installs.lock() else {
            return;
        };
        if installs.by_env.get(env) == Some(&programs) {
            return;
        }
        installs.by_env.insert(env.clone(), programs);
        let Some(path) = &installs.path else {
            return;
        };
        let saved: Vec<SavedInstalls> = (installs.by_env.iter())
            .map(|(env, agents)| SavedInstalls {
                env: env.clone(),
                agents: agents.clone(),
            })
            .collect();
        if let Ok(json) = serde_json::to_vec_pretty(&saved) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(error) = std::fs::write(path, json) {
                crate::logs::warn("updates", format!("{}: {error}", path.display()));
            }
        }
    }

    /// The variables a terminal in `env` gets so that the agents the bell
    /// updates there do not check for updates themselves. Cold: called
    /// when a terminal starts.
    pub fn update_vars(&self, env: &Environment) -> Vec<(&'static str, &'static str)> {
        let Some(env) = installs_env(env) else {
            return Vec::new();
        };
        let Ok(installs) = self.installs.lock() else {
            return Vec::new();
        };
        let Some(programs) = installs.by_env.get(env) else {
            return Vec::new();
        };
        (Agent::all().into_iter())
            .filter(|agent| programs.iter().any(|program| program == agent.program()))
            .flat_map(|agent| update_off_vars(agent).iter().copied())
            .collect()
    }

    /// The notifications, newest first.
    pub fn items(&self) -> Vec<Notification> {
        self.list
            .lock()
            .map(|list| list.items.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    /// The unread notifications as the list shows them: the outdated
    /// integrations of several agents share one card, so they count once.
    pub fn unread(&self) -> usize {
        self.list
            .lock()
            .map(|list| {
                let unread = list.items.iter().filter(|item| !item.read).count();
                let outdated = || {
                    list.items.iter().filter(|item| {
                        !item.busy && matches!(item.topic, Topic::IntegrationOutdated { .. })
                    })
                };
                if outdated().count() < 2 {
                    return unread;
                }
                let grouped = outdated().filter(|item| !item.read).count();
                unread - grouped + grouped.min(1)
            })
            .unwrap_or(0)
    }

    /// Adds a notification. One that reports on the same subject as an
    /// older one replaces it.
    pub fn push(&self, topic: Topic, read: bool) {
        self.edit(|list| list.push(topic, read));
    }

    pub fn mark_all_read(&self) {
        let any = self
            .list
            .lock()
            .map(|list| list.items.iter().any(|item| !item.read))
            .unwrap_or(false);
        if any {
            self.edit(|list| list.items.iter_mut().for_each(|item| item.read = true));
        }
    }

    pub fn dismiss(&self, id: u64) {
        self.edit(|list| {
            if let Some(index) = list.items.iter().position(|item| item.id == id) {
                let item = list.items.remove(index);
                if let Some(item) = item
                    && item.topic.actionable()
                {
                    list.dismissed.push(item.topic);
                }
            }
        });
    }

    /// Removes every notification whose update does not run.
    pub fn clear(&self) {
        self.edit(|list| {
            let (busy, gone): (VecDeque<_>, VecDeque<_>) =
                list.items.drain(..).partition(|item| item.busy);
            list.items = busy;
            list.dismissed.extend(
                gone.into_iter()
                    .map(|item| item.topic)
                    .filter(Topic::actionable),
            );
        });
    }

    /// True once after the list changed. Allocation-free, called per poll.
    pub fn changed(&self) -> bool {
        let revision = self.revision.load(Ordering::Acquire);
        self.shown.swap(revision, Ordering::AcqRel) != revision
    }

    /// True once after the schedule thread found a check due.
    pub fn take_due(&self) -> bool {
        self.due.swap(false, Ordering::AcqRel)
    }

    pub fn checking(&self) -> bool {
        self.checking.load(Ordering::Acquire)
    }

    fn edit(&self, change: impl FnOnce(&mut List)) {
        if let Ok(mut list) = self.list.lock() {
            change(&mut list);
        }
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn signal(&self, wake: &OnceLock<RedrawSignal>) {
        self.revision.fetch_add(1, Ordering::Release);
        if let Some(signal) = wake.get() {
            signal.request_redraw();
        }
    }

    /// Marks a check due shortly after start, then every
    /// [`CHECK_INTERVAL`], and wakes the UI each time.
    pub fn schedule(&self, wake: Arc<OnceLock<RedrawSignal>>) {
        let due = self.due.clone();
        let _ = std::thread::Builder::new()
            .name("update-schedule".into())
            .spawn(move || {
                let mut wait = FIRST_CHECK;
                loop {
                    std::thread::sleep(wait);
                    due.store(true, Ordering::Release);
                    if let Some(signal) = wake.get() {
                        signal.request_redraw();
                    }
                    wait = CHECK_INTERVAL;
                }
            });
    }

    /// Checks every environment in `envs` for outdated agent integrations
    /// and agent releases, and the release sources for a newer app release,
    /// on a worker thread. With `auto_update`, an installation that updates
    /// itself installs that release right away. Does nothing while a check
    /// runs.
    pub fn check(
        &self,
        envs: Vec<Environment>,
        auto_update: bool,
        wake: Arc<OnceLock<RedrawSignal>>,
    ) {
        if self.checking.swap(true, Ordering::AcqRel) {
            return;
        }
        self.revision.fetch_add(1, Ordering::Release);
        let center = self.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                for env in envs {
                    let (found, installed) = check_env(&env);
                    center.set_installs(&env, &installed);
                    center.edit(|list| {
                        list.items.retain(|item| {
                            item.busy || !item.topic.checked_on(&env) || found.contains(&item.topic)
                        });
                        for topic in found {
                            list.push(topic, false);
                        }
                    });
                    center.signal(&wake);
                }
                if let Some(updater) = AppUpdater::new() {
                    center.check_app(&updater, auto_update, &wake);
                }
                center.checking.store(false, Ordering::Release);
                center.signal(&wake);
            });
        if spawned.is_err() {
            self.checking.store(false, Ordering::Release);
        }
    }

    /// Asks the release sources for a newer app release and installs it
    /// or reports it. Blocking; runs on the check thread.
    fn check_app(&self, updater: &AppUpdater, auto_update: bool, wake: &OnceLock<RedrawSignal>) {
        let found = match updater.channel.check(env!("CARGO_PKG_VERSION")) {
            Ok(found) => found,
            Err(error) => {
                eprintln!("scriptschnell-term: update check: {error}");
                crate::logs::warn("updates", format!("update check: {error}"));
                return;
            }
        };
        let installed = self
            .installed_app
            .lock()
            .ok()
            .and_then(|installed| installed.clone());
        let found = found.filter(|manifest| installed.as_ref() != Some(&manifest.version));
        let release = |item: &Notification| {
            !item.busy
                && matches!(
                    item.topic,
                    Topic::AppUpdate { .. } | Topic::AppRelease { .. }
                )
        };
        let Some(manifest) = found else {
            self.edit(|list| list.items.retain(|item| !release(item)));
            return;
        };
        let version = manifest.version.clone();
        if updater.target == Target::Notify {
            self.edit(|list| list.push(Topic::AppRelease { version }, false));
        } else if auto_update {
            let topic = self.install_app(updater, &manifest);
            self.edit(|list| {
                list.items.retain(|item| !release(item));
                list.push(topic, false);
            });
        } else {
            self.edit(|list| list.push(Topic::AppUpdate { version }, false));
        }
        self.signal(wake);
    }

    /// Installs `manifest` and reports how it went.
    fn install_app(&self, updater: &AppUpdater, manifest: &Manifest) -> Topic {
        match updater.channel.install_to(manifest, &updater.target) {
            Ok(()) => {
                if let Ok(mut installed) = self.installed_app.lock() {
                    *installed = Some(manifest.version.clone());
                }
                Topic::AppUpdated {
                    version: manifest.version.clone(),
                }
            }
            Err(error) => Topic::AppUpdateFailed {
                error: error.to_string(),
            },
        }
    }

    /// Runs the update notification `id` offers, on a worker thread. It is
    /// replaced by an [`Topic::Updated`] or [`Topic::Failed`] notification.
    pub fn run(&self, id: u64, wake: Arc<OnceLock<RedrawSignal>>) {
        self.run_where(|item| item.id == id, wake);
    }

    /// Runs the updates of the notifications `ids`, one after another on one
    /// worker thread.
    pub fn run_ids(&self, ids: Vec<u64>, wake: Arc<OnceLock<RedrawSignal>>) {
        self.run_where(move |item| ids.contains(&item.id), wake);
    }

    /// Runs every update the notifications offer, one after another on one
    /// worker thread, so two package managers never run in the same
    /// environment at once.
    pub fn run_all(&self, wake: Arc<OnceLock<RedrawSignal>>) {
        self.run_where(|_| true, wake);
    }

    /// Runs the updates of the notifications `pick` selects, in order on a
    /// worker thread.
    fn run_where(&self, pick: impl Fn(&Notification) -> bool, wake: Arc<OnceLock<RedrawSignal>>) {
        let jobs = self.claim(pick);
        if jobs.is_empty() {
            return;
        }
        let center = self.clone();
        let _ = std::thread::Builder::new()
            .name("update".into())
            .spawn(move || {
                for (id, topic) in jobs {
                    let topic = match topic {
                        Topic::AppUpdate { .. } => center.install_app_update(),
                        topic => match perform(topic) {
                            Some(topic) => topic,
                            None => continue,
                        },
                    };
                    center.edit(|list| {
                        list.items.retain(|item| item.id != id);
                        list.push(topic, false);
                    });
                    center.signal(&wake);
                }
            });
    }

    /// Marks the actionable notifications `pick` selects busy and returns
    /// their ids and topics, oldest first.
    fn claim(&self, pick: impl Fn(&Notification) -> bool) -> Vec<(u64, Topic)> {
        let mut jobs = Vec::new();
        self.edit(|list| {
            for item in list.items.iter_mut() {
                if !item.busy && item.topic.actionable() && pick(item) {
                    item.busy = true;
                    jobs.push((item.id, item.topic.clone()));
                }
            }
        });
        jobs
    }
}

/// Runs the update `topic` offers and returns the notification that
/// reports how it went.
fn perform(topic: Topic) -> Option<Topic> {
    let done = perform_update(topic)?;
    if let Topic::Failed { agent, env, error } = &done {
        crate::logs::error(
            "updates",
            format!("{} on {}: {error}", agent.name(), env.label()),
        );
    }
    Some(done)
}

fn perform_update(topic: Topic) -> Option<Topic> {
    Some(match topic {
        Topic::IntegrationOutdated { agent, env } => match agents::reinstall(&env, agent) {
            Ok(()) => Topic::Updated { agent, env },
            Err(error) => Topic::Failed { agent, env, error },
        },
        Topic::AgentUpdate {
            agent,
            env,
            command,
            ..
        } => match run_command(&env, &command) {
            Ok(()) => Topic::Updated { agent, env },
            Err(error) => Topic::Failed { agent, env, error },
        },
        _ => return None,
    })
}

/// Where this build finds its releases and how it takes them.
struct AppUpdater {
    channel: Channel,
    target: Target,
}

impl AppUpdater {
    /// `None` for a build without a release key, such as a local `cargo
    /// build`, and on platforms without releases.
    fn new() -> Option<Self> {
        let platform = cmdterm_update::PLATFORM?;
        let key = cmdterm_update::release_key()?;
        Some(Self {
            channel: Channel::new(
                &cmdterm_update::sources(cmdterm_update::release_repo()),
                platform,
                key,
                crate::forge::http_proxy(),
            ),
            target: cmdterm_update::target(),
        })
    }
}

impl Notifications {
    /// Downloads the newest release, checks it against the signed manifest
    /// and installs it. Asks the sources again rather than trusting the
    /// earlier check.
    fn install_app_update(&self) -> Topic {
        let failed = |error: &str| Topic::AppUpdateFailed {
            error: error.to_owned(),
        };
        let Some(updater) = AppUpdater::new() else {
            return failed("this build does not update itself");
        };
        match updater.channel.check(env!("CARGO_PKG_VERSION")) {
            Ok(Some(manifest)) => self.install_app(&updater, &manifest),
            Ok(None) => failed("no newer release"),
            Err(error) => failed(&error.to_string()),
        }
    }
}

/// The GitHub page of release `version`.
pub fn app_release_page(version: &str) -> String {
    cmdterm_update::release_page(cmdterm_update::release_repo(), version)
}

/// Removes what an earlier app update left: on Windows the replaced files,
/// which stay locked while the old version runs, and an unfinished
/// download.
pub fn remove_update_leftovers() {
    match cmdterm_update::target() {
        Target::Replace(dir) => cmdterm_update::remove_leftovers(&dir),
        Target::AppImage(path) => cmdterm_update::remove_appimage_leftover(&path),
        Target::Notify => {}
    }
}

/// Runs `command` on `env`; the error is its last line of output.
fn run_command(env: &Environment, command: &[String]) -> Result<(), String> {
    let output = env
        .command(&command[0])
        .args(&command[1..])
        .output()
        .map_err(|error| format!("{}: {error}", command.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default();
    Err(format!("{}: {last}", command.join(" ")))
}

/// What one environment has to report, and the agents installed there
/// through a package manager. Blocking.
fn check_env(env: &Environment) -> (Vec<Topic>, Vec<Agent>) {
    let _ = agents::refresh_scripts(env);
    let mut found = Vec::new();
    for agent in Agent::all() {
        if agents::integration_outdated(env, agent) {
            found.push(Topic::IntegrationOutdated {
                agent,
                env: env.clone(),
            });
        }
    }
    let mut installed = Vec::new();
    found.extend(npm_updates(env, &mut installed));
    found.extend(mise_updates(env, &mut installed));
    found.extend(uv_updates(env, &mut installed));
    found.extend(brew_updates(env, &mut installed));
    found.extend(winget_updates(env, &mut installed));
    (found, installed)
}

/// The npm packages each agent is published as.
pub(crate) fn npm_packages(agent: Agent) -> &'static [&'static str] {
    match agent {
        Agent::ClaudeCode => &["@anthropic-ai/claude-code"],
        Agent::Codex => &["@openai/codex"],
        // opencode moved to @opencode/cli with 2.0.
        Agent::OpenCode => &["@opencode/cli", "opencode-ai"],
        Agent::Pi => &[
            "@earendil-works/pi-coding-agent",
            "@mariozechner/pi-coding-agent",
        ],
        Agent::Copilot => &["@github/copilot"],
        Agent::Qwen => &["@qwen-code/qwen-code"],
        Agent::Gemini => &["@google/gemini-cli"],
        Agent::Kimi => &["@moonshot-ai/kimi-code"],
        // Published on PyPI only, see [`pypi_packages`].
        Agent::Vibe => &[],
        // Updates itself, or through its Homebrew cask.
        Agent::Antigravity => &[],
        Agent::Custom(agent) => agent.npm,
    }
}

/// The PyPI packages each agent is published as, for uv and mise's pipx
/// backend.
pub(crate) fn pypi_packages(agent: Agent) -> &'static [&'static str] {
    match agent {
        Agent::Vibe => &["mistral-vibe"],
        _ => &[],
    }
}

/// The agent a PyPI package `name` is, compared by its normalized name
/// (PEP 503: case and runs of `-`, `_` and `.` do not matter).
fn pypi_agent(name: &str) -> Option<Agent> {
    let normalize = |name: &str| {
        let mut out = String::with_capacity(name.len());
        for c in name.chars() {
            if matches!(c, '-' | '_' | '.') {
                if !out.ends_with('-') {
                    out.push('-');
                }
            } else {
                out.push(c.to_ascii_lowercase());
            }
        }
        out
    };
    let name = normalize(name);
    Agent::all().into_iter().find(|agent| {
        pypi_packages(*agent)
            .iter()
            .any(|package| normalize(package) == name)
    })
}

/// The agent a mise tool name stands for: a registry short name, an npm
/// backend with one of [`npm_packages`], or a pipx backend with one of
/// [`pypi_packages`].
fn mise_agent(tool: &str) -> Option<Agent> {
    let short = match tool {
        "claude" | "claude-code" => Some(Agent::ClaudeCode),
        "codex" => Some(Agent::Codex),
        "opencode" => Some(Agent::OpenCode),
        "pi" => Some(Agent::Pi),
        "copilot" | "copilot-cli" => Some(Agent::Copilot),
        "qwen" | "qwen-code" => Some(Agent::Qwen),
        "gemini" | "gemini-cli" => Some(Agent::Gemini),
        "antigravity-cli" | "agy" => Some(Agent::Antigravity),
        _ => Agent::all()
            .into_iter()
            .find(|agent| agent.extension().is_some() && agent.program() == tool),
    };
    short
        .or_else(|| {
            let package = tool.strip_prefix("npm:")?;
            Agent::all()
                .into_iter()
                .find(|agent| npm_packages(*agent).contains(&package))
        })
        .or_else(|| pypi_agent(tool.strip_prefix("pipx:")?))
}

/// Agent packages in `npm ls -g --depth=0 --json` output, with their
/// versions.
fn parse_npm_ls(json: &str) -> Vec<(Agent, String, String)> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let Some(dependencies) = root.get("dependencies").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for agent in Agent::all() {
        for package in npm_packages(agent) {
            if let Some(version) = dependencies
                .get(*package)
                .and_then(|dependency| dependency.get("version"))
                .and_then(Value::as_str)
            {
                found.push((agent, (*package).to_owned(), version.to_owned()));
            }
        }
    }
    found
}

/// Active agent tools in `mise ls --json` output: the tool, its version,
/// and the version the configuration asks for.
fn parse_mise_ls(json: &str) -> Vec<(Agent, String, String, Option<String>)> {
    let Ok(Value::Object(tools)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (tool, versions) in tools {
        let Some(agent) = mise_agent(&tool) else {
            continue;
        };
        let active = versions.as_array().into_iter().flatten().find(|version| {
            version.get("active").and_then(Value::as_bool) == Some(true)
                && version.get("installed").and_then(Value::as_bool) != Some(false)
        });
        if let Some(active) = active
            && let Some(version) = active.get("version").and_then(Value::as_str)
        {
            let requested = active
                .get("requested_version")
                .and_then(Value::as_str)
                .map(str::to_owned);
            found.push((agent, tool.clone(), version.to_owned(), requested));
        }
    }
    found
}

/// The first line of a successful command's output.
fn first_line(env: &Environment, program: &str, args: &[&str]) -> Option<String> {
    let output = env
        .command(program)
        .args(args.iter().copied())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.to_owned())
}

/// Agents installed with `npm install -g` that have a newer release; the
/// installed ones go to `installed`, also those npm cannot write to.
fn npm_updates(env: &Environment, installed_agents: &mut Vec<Agent>) -> Vec<Topic> {
    // `npm ls` exits non-zero for problems in unrelated packages, so its
    // output counts even then.
    let Ok(output) = env
        .command("npm")
        .args(["ls", "-g", "--depth=0", "--json"])
        .output()
    else {
        return Vec::new();
    };
    let installed = parse_npm_ls(&String::from_utf8_lossy(&output.stdout));
    if installed.is_empty() {
        return Vec::new();
    }
    installed_agents.extend(installed.iter().map(|(agent, ..)| *agent));
    let root = first_line(env, "npm", &["root", "-g"]);
    let mut found = Vec::new();
    for (agent, package, current) in installed {
        if let Some(root) = &root
            && !npm_writable(env, root, &package)
        {
            continue;
        }
        let Some(latest) = first_line(env, "npm", &["view", &package, "version"]) else {
            continue;
        };
        if newer(&latest, &current) {
            found.push(Topic::AgentUpdate {
                agent,
                env: env.clone(),
                manager: Manager::Npm,
                current,
                latest,
                command: vec![
                    "npm".into(),
                    "install".into(),
                    "-g".into(),
                    format!("{package}@latest"),
                ],
            });
        }
    }
    found
}

/// The directory `npm install -g` replaces `package` in: the scope's
/// directory for a scoped package, else the global `node_modules`.
fn npm_install_dir(root: &str, package: &str) -> String {
    match package.split_once('/') {
        Some((scope, _)) => format!("{}/{scope}", root.trim_end_matches(['/', '\\'])),
        None => root.to_owned(),
    }
}

/// Whether `npm install -g` can replace `package` without root. A system
/// package manager such as pacman installs agents like Gemini CLI into a
/// root-owned global prefix; npm fails there with `EACCES`, and the update
/// belongs to that package manager anyway. Where `test` cannot run, as on
/// Windows, the package counts as writable.
fn npm_writable(env: &Environment, root: &str, package: &str) -> bool {
    match env
        .command("test")
        .args(["-w", &npm_install_dir(root, package)])
        .output()
    {
        Ok(output) => output.status.success(),
        Err(_) => true,
    }
}

/// Agents installed with mise that have a newer release; the installed ones
/// go to `installed`.
fn mise_updates(env: &Environment, installed: &mut Vec<Agent>) -> Vec<Topic> {
    let Some(json) = success_stdout(env, "mise", &["ls", "--json"]) else {
        return Vec::new();
    };
    let tools = parse_mise_ls(&json);
    installed.extend(tools.iter().map(|(agent, ..)| *agent));
    let mut found = Vec::new();
    for (agent, tool, current, requested) in tools {
        let Some(latest) = first_line(env, "mise", &["latest", &tool]) else {
            continue;
        };
        if newer(&latest, &current) {
            found.push(Topic::AgentUpdate {
                agent,
                env: env.clone(),
                manager: Manager::Mise,
                current,
                latest,
                command: mise_upgrade(&tool, requested.as_deref()),
            });
        }
    }
    found
}

/// An agent in `uv tool list --show-version-specifiers` output.
#[derive(Debug, PartialEq, Eq)]
struct UvTool {
    agent: Agent,
    package: String,
    current: String,
    /// The newest release, which `--outdated` adds.
    latest: Option<String>,
    /// Whether the install asked for a version, as in `[required: ==3.1]`.
    pinned: bool,
}

/// Agents in `uv tool list --show-version-specifiers` output, with
/// `--outdated` or without. A tool's line reads `mistral-vibe v3.1.5
/// [required: ==3.1.5] [latest: 3.2.0]`, followed by its executables as
/// `- vibe` lines.
fn parse_uv_list(text: &str) -> Vec<UvTool> {
    let mut found = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('-') {
            continue;
        }
        let mut words = line.splitn(3, ' ');
        let (Some(package), Some(version)) = (words.next(), words.next()) else {
            continue;
        };
        let Some(agent) = pypi_agent(package) else {
            continue;
        };
        let rest = words.next().unwrap_or_default();
        let latest = rest
            .split_once("[latest: ")
            .and_then(|(_, latest)| latest.split_once(']'))
            .map(|(latest, _)| latest.trim())
            .filter(|latest| !latest.is_empty())
            .map(str::to_owned);
        found.push(UvTool {
            agent,
            package: package.to_owned(),
            current: version.strip_prefix('v').unwrap_or(version).to_owned(),
            latest,
            pinned: rest.contains("[required: "),
        });
    }
    found
}

/// Agents installed with `uv tool install` that have a newer release; the
/// installed ones go to `installed`. uv asks the index itself, and only
/// when an agent is installed; an older uv without `--outdated` fails,
/// which finds nothing.
fn uv_updates(env: &Environment, installed: &mut Vec<Agent>) -> Vec<Topic> {
    let list = ["tool", "list", "--show-version-specifiers"];
    let Some(text) = success_stdout(env, "uv", &list) else {
        return Vec::new();
    };
    let tools = parse_uv_list(&text);
    if tools.is_empty() {
        return Vec::new();
    }
    installed.extend(tools.iter().map(|tool| tool.agent));
    let outdated = ["tool", "list", "--outdated", "--show-version-specifiers"];
    let Some(text) = success_stdout(env, "uv", &outdated) else {
        return Vec::new();
    };
    parse_uv_list(&text)
        .into_iter()
        .filter_map(|tool| {
            Some(Topic::AgentUpdate {
                agent: tool.agent,
                env: env.clone(),
                manager: Manager::Uv,
                command: uv_upgrade(&tool.package, tool.pinned),
                current: tool.current,
                latest: tool.latest?,
            })
        })
        .collect()
}

/// The Homebrew agent `name` is, as a cask or a formula. A tap's formula,
/// such as `anomalyco/tap/opencode-v2`, counts by its last name part.
fn brew_agent(name: &str, cask: bool) -> Option<Agent> {
    let name = name.rsplit('/').next().unwrap_or(name);
    let agent = if cask {
        match name {
            "claude-code" | "claude-code@latest" => Agent::ClaudeCode,
            "codex" => Agent::Codex,
            "copilot-cli" | "copilot-cli@prerelease" => Agent::Copilot,
            "antigravity-cli" => Agent::Antigravity,
            _ => return None,
        }
    } else {
        match name {
            "opencode" | "opencode-v2" => Agent::OpenCode,
            "pi-coding-agent" => Agent::Pi,
            "qwen-code" => Agent::Qwen,
            "gemini-cli" => Agent::Gemini,
            "kimi-code" => Agent::Kimi,
            "mistral-vibe" => Agent::Vibe,
            _ => return None,
        }
    };
    Some(agent)
}

/// An outdated agent in `brew outdated --json=v2` output.
#[derive(Debug, PartialEq, Eq)]
struct BrewOutdated {
    agent: Agent,
    /// The formula's full name or the cask's token.
    name: String,
    cask: bool,
    current: String,
    latest: String,
}

/// Outdated agents in `brew outdated --json=v2` output. A pinned formula
/// stays where the user pinned it.
fn parse_brew_outdated(json: &str) -> Vec<BrewOutdated> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (key, cask) in [("formulae", false), ("casks", true)] {
        for item in root
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(agent) = brew_agent(name, cask) else {
                continue;
            };
            if item.get("pinned").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let current = (item.get("installed_versions").and_then(Value::as_array))
                .and_then(|versions| versions.last())
                .and_then(Value::as_str);
            let latest = item.get("current_version").and_then(Value::as_str);
            if let (Some(current), Some(latest)) = (current, latest) {
                found.push(BrewOutdated {
                    agent,
                    name: name.to_owned(),
                    cask,
                    current: current.to_owned(),
                    latest: latest.to_owned(),
                });
            }
        }
    }
    found
}

/// Agents installed with Homebrew that have a newer release; the installed
/// ones go to `installed`. `brew outdated` only runs when an agent is
/// installed. It includes casks that update themselves, such as Copilot
/// CLI's, since the app turns that off in its terminals.
fn brew_updates(env: &Environment, installed: &mut Vec<Agent>) -> Vec<Topic> {
    let before = installed.len();
    for (kind, cask) in [("--formula", false), ("--cask", true)] {
        if let Some(list) = success_stdout(env, "brew", &["list", kind, "-1"]) {
            installed
                .extend((list.lines().map(str::trim)).filter_map(|name| brew_agent(name, cask)));
        }
    }
    if installed.len() == before {
        return Vec::new();
    }
    // Its exit status is no verdict on the list it prints.
    let Ok(output) = env
        .command("brew")
        .args(["outdated", "--json=v2", "--greedy-auto-updates"])
        .output()
    else {
        return Vec::new();
    };
    parse_brew_outdated(&String::from_utf8_lossy(&output.stdout))
        .into_iter()
        .map(|item| Topic::AgentUpdate {
            agent: item.agent,
            env: env.clone(),
            manager: Manager::Brew,
            command: brew_upgrade(&item.name, item.cask),
            current: item.current,
            latest: item.latest,
        })
        .collect()
}

/// The command that installs the newest formula or cask `name`.
/// `--greedy` lets a cask that updates itself upgrade too.
fn brew_upgrade(name: &str, cask: bool) -> Vec<String> {
    let args: &[&str] = if cask {
        &["brew", "upgrade", "--cask", "--greedy", name]
    } else {
        &["brew", "upgrade", name]
    };
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// The winget packages each agent is published as.
fn winget_packages(agent: Agent) -> &'static [&'static str] {
    match agent {
        Agent::ClaudeCode => &["Anthropic.ClaudeCode"],
        Agent::Codex => &["OpenAI.Codex"],
        Agent::OpenCode => &["Anomaly.OpenCode"],
        Agent::Copilot => &["GitHub.Copilot", "GitHub.Copilot.Prerelease"],
        Agent::Kimi => &["MoonshotAI.KimiCodeCLI"],
        Agent::Vibe => &["MistralAI.MistralVibe"],
        Agent::Antigravity => &["Google.AntigravityCLI"],
        Agent::Pi | Agent::Qwen | Agent::Gemini | Agent::Custom(_) => &[],
    }
}

/// The words after package `id` in the row of a winget table that lists
/// it. winget translates the headers but not ids, versions or source
/// names, so the row is found by its id. Its progress spinner ends in a
/// carriage return, and only what comes after the last one counts.
fn winget_row<'a>(text: &'a str, id: &str) -> Option<Vec<&'a str>> {
    text.lines().find_map(|line| {
        let line = line.rsplit('\r').next().unwrap_or(line);
        let words: Vec<&str> = line.split_whitespace().collect();
        let at = words
            .iter()
            .rposition(|word| word.eq_ignore_ascii_case(id))?;
        Some(words[at + 1..].to_vec())
    })
}

/// The installed version of package `id` in `winget list --source winget`
/// output, and the newer one winget offers. The row ends in the version,
/// the Available column when there is a newer release, and the source. A
/// version winget does not know exactly reads `< 1.2`.
fn parse_winget_list(text: &str, id: &str) -> Option<(String, Option<String>)> {
    let words = winget_row(text, id)?;
    let (_source, columns) = words.split_last()?;
    let mut versions = Vec::new();
    let mut bound = None;
    for word in columns {
        if matches!(*word, "<" | ">") {
            bound = Some(*word);
            continue;
        }
        versions.push(match bound.take() {
            Some(bound) => format!("{bound} {word}"),
            None => (*word).to_owned(),
        });
    }
    let mut versions = versions.into_iter();
    match (versions.next(), versions.next(), versions.next()) {
        (Some(current), latest, None) => Some((current, latest)),
        _ => None,
    }
}

/// Agents installed with winget that have a newer release; the installed
/// ones go to `installed`. Only Windows has winget, so the check ends when
/// `winget --version` fails. Each package gets its own `winget list`,
/// whose one row is never cut to fit the table's width. A pinned package
/// stays where the user pinned it.
fn winget_updates(env: &Environment, installed: &mut Vec<Agent>) -> Vec<Topic> {
    if success_stdout(env, "winget", &["--version"]).is_none() {
        return Vec::new();
    }
    let mut outdated = Vec::new();
    for agent in Agent::all() {
        for id in winget_packages(agent) {
            let list = [
                "list",
                "--id",
                id,
                "--exact",
                "--source",
                "winget",
                "--accept-source-agreements",
                "--disable-interactivity",
            ];
            let Some(text) = success_stdout(env, "winget", &list) else {
                continue;
            };
            let Some((current, latest)) = parse_winget_list(&text, id) else {
                continue;
            };
            installed.push(agent);
            if let Some(latest) = latest {
                outdated.push((agent, *id, current, latest));
            }
        }
    }
    if outdated.is_empty() {
        return Vec::new();
    }
    let pins = success_stdout(env, "winget", &["pin", "list", "--disable-interactivity"])
        .unwrap_or_default();
    outdated
        .into_iter()
        .filter(|(_, id, ..)| winget_row(&pins, id).is_none())
        .map(|(agent, id, current, latest)| Topic::AgentUpdate {
            agent,
            env: env.clone(),
            manager: Manager::Winget,
            command: winget_upgrade(id),
            current,
            latest,
        })
        .collect()
}

/// The command that installs the newest release of winget package `id`.
fn winget_upgrade(id: &str) -> Vec<String> {
    [
        "winget",
        "upgrade",
        "--id",
        id,
        "--exact",
        "--source",
        "winget",
        "--silent",
        "--accept-source-agreements",
        "--accept-package-agreements",
        "--disable-interactivity",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The output of a successful command.
fn success_stdout(env: &Environment, program: &str, args: &[&str]) -> Option<String> {
    let output = env
        .command(program)
        .args(args.iter().copied())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The command that installs the newest `package`. `uv tool upgrade` keeps
/// a pinned version, so a pinned install is replaced with `@latest`.
fn uv_upgrade(package: &str, pinned: bool) -> Vec<String> {
    if pinned {
        vec![
            "uv".to_owned(),
            "tool".to_owned(),
            "install".to_owned(),
            format!("{package}@latest"),
        ]
    } else {
        ["uv", "tool", "upgrade", package]
            .map(str::to_owned)
            .to_vec()
    }
}

/// The command that installs the newest `tool`. A pinned version needs
/// `--bump`, which also writes the new version into the configuration.
fn mise_upgrade(tool: &str, requested: Option<&str>) -> Vec<String> {
    let mut command = vec!["mise".to_owned(), "upgrade".to_owned()];
    if requested.is_some_and(|requested| requested != "latest") {
        command.push("--bump".to_owned());
    }
    command.push(tool.to_owned());
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(latest: &str) -> Topic {
        Topic::AgentUpdate {
            agent: Agent::Codex,
            env: Environment::Local,
            manager: Manager::Npm,
            current: "1.0.0".into(),
            latest: latest.into(),
            command: Vec::new(),
        }
    }

    #[test]
    fn npm_install_dir_is_the_scope_directory() {
        assert_eq!(
            npm_install_dir("/usr/lib/node_modules", "@google/gemini-cli"),
            "/usr/lib/node_modules/@google"
        );
        assert_eq!(
            npm_install_dir("/usr/lib/node_modules/", "opencode-ai"),
            "/usr/lib/node_modules/"
        );
    }

    #[test]
    fn npm_ls_finds_agent_packages() {
        let json = r#"{"name":"lib","dependencies":{
            "@anthropic-ai/claude-code":{"version":"2.1.0"},
            "typescript":{"version":"6.0.3"},
            "@mariozechner/pi-coding-agent":{"version":"0.70.0"}}}"#;
        let found = parse_npm_ls(json);
        assert_eq!(
            found,
            [
                (
                    Agent::ClaudeCode,
                    "@anthropic-ai/claude-code".into(),
                    "2.1.0".into()
                ),
                (
                    Agent::Pi,
                    "@mariozechner/pi-coding-agent".into(),
                    "0.70.0".into()
                ),
            ]
        );
        assert!(parse_npm_ls("not json").is_empty());
    }

    #[test]
    fn mise_ls_takes_the_active_version() {
        let json = r#"{
            "claude-code": [
                {"version":"2.1.302","installed":true,"active":false},
                {"version":"2.1.304","requested_version":"latest","installed":true,"active":true}
            ],
            "npm:@openai/codex": [
                {"version":"0.150.0","requested_version":"0.150","installed":true,"active":true}
            ],
            "usage": [{"version":"7.1.0","active":true}],
            "opencode": [{"version":"1.0.0","installed":true,"active":false}]
        }"#;
        let mut found = parse_mise_ls(json);
        found.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            found,
            [
                (
                    Agent::ClaudeCode,
                    "claude-code".into(),
                    "2.1.304".into(),
                    Some("latest".into())
                ),
                (
                    Agent::Codex,
                    "npm:@openai/codex".into(),
                    "0.150.0".into(),
                    Some("0.150".into())
                ),
            ]
        );
    }

    #[test]
    fn mise_pipx_backend_finds_mistral_vibe() {
        assert_eq!(mise_agent("pipx:mistral-vibe"), Some(Agent::Vibe));
        assert_eq!(mise_agent("pipx:Mistral_Vibe"), Some(Agent::Vibe));
        assert_eq!(mise_agent("pipx:black"), None);
        let json = r#"{"pipx:mistral-vibe": [
            {"version":"3.1.5","requested_version":"latest","installed":true,"active":true}
        ]}"#;
        assert_eq!(
            parse_mise_ls(json),
            [(
                Agent::Vibe,
                "pipx:mistral-vibe".into(),
                "3.1.5".into(),
                Some("latest".into())
            )]
        );
    }

    #[test]
    fn uv_list_finds_agent_tools() {
        let text = "cowsay v5.0 [latest: 6.1]\n- cowsay\n\
            mistral-vibe v3.1.5 [latest: 3.2.0]\n- vibe\n- vibe-acp\n\
            Mistral_Vibe v3.0.0 [required: ==3.0.0]\n- vibe\n";
        let found = parse_uv_list(text);
        assert_eq!(
            found,
            [
                UvTool {
                    agent: Agent::Vibe,
                    package: "mistral-vibe".into(),
                    current: "3.1.5".into(),
                    latest: Some("3.2.0".into()),
                    pinned: false,
                },
                UvTool {
                    agent: Agent::Vibe,
                    package: "Mistral_Vibe".into(),
                    current: "3.0.0".into(),
                    latest: None,
                    pinned: true,
                },
            ]
        );
        assert!(parse_uv_list("No tools installed").is_empty());
        assert_eq!(
            uv_upgrade("mistral-vibe", false),
            ["uv", "tool", "upgrade", "mistral-vibe"]
        );
        assert_eq!(
            uv_upgrade("mistral-vibe", true),
            ["uv", "tool", "install", "mistral-vibe@latest"]
        );
    }

    #[test]
    fn brew_outdated_finds_agent_formulae_and_casks() {
        let json = r#"{
            "formulae": [
                {"name":"gemini-cli","installed_versions":["0.70.0"],"current_version":"0.71.1","pinned":false,"pinned_version":null},
                {"name":"anomalyco/tap/opencode-v2","installed_versions":["2.4.0"],"current_version":"2.4.3","pinned":false,"pinned_version":null},
                {"name":"qwen-code","installed_versions":["0.29.0"],"current_version":"0.29.1","pinned":true,"pinned_version":"0.29.0"},
                {"name":"wget","installed_versions":["1.24"],"current_version":"1.25","pinned":false,"pinned_version":null}
            ],
            "casks": [
                {"name":"copilot-cli","installed_versions":["1.0.100"],"current_version":"1.0.119"},
                {"name":"codex","installed_versions":["0.172.0"],"current_version":"0.173.0"},
                {"name":"gemini-cli","installed_versions":["1"],"current_version":"2"}
            ]
        }"#;
        let found = parse_brew_outdated(json);
        let summary: Vec<_> = (found.iter())
            .map(|item| {
                (
                    item.agent,
                    item.name.as_str(),
                    item.cask,
                    item.latest.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (Agent::Gemini, "gemini-cli", false, "0.71.1"),
                (Agent::OpenCode, "anomalyco/tap/opencode-v2", false, "2.4.3"),
                (Agent::Copilot, "copilot-cli", true, "1.0.119"),
                (Agent::Codex, "codex", true, "0.173.0"),
            ]
        );
        assert_eq!(found[0].current, "0.70.0");
        assert!(parse_brew_outdated("not json").is_empty());
        assert_eq!(
            brew_upgrade("copilot-cli", true),
            ["brew", "upgrade", "--cask", "--greedy", "copilot-cli"]
        );
        assert_eq!(
            brew_upgrade("gemini-cli", false),
            ["brew", "upgrade", "gemini-cli"]
        );
    }

    #[test]
    fn winget_list_finds_the_installed_and_available_versions() {
        let outdated = "\r   - \r   \\ \r                                    \r\
            Name        Id                   Version Available Source\n\
            ---------------------------------------------------------\n\
            Claude Code Anthropic.ClaudeCode 2.1.300 2.1.341   winget\n";
        assert_eq!(
            parse_winget_list(outdated, "Anthropic.ClaudeCode"),
            Some(("2.1.300".into(), Some("2.1.341".into())))
        );
        // Without a newer release the Available column is gone; German
        // headers change nothing.
        let current = "Name           Id            Version Quelle\n\
            -------------------------------------------\n\
            GitHub Copilot GitHub.Copilot 1.0.125 winget\n";
        assert_eq!(
            parse_winget_list(current, "GitHub.Copilot"),
            Some(("1.0.125".into(), None))
        );
        let bounded = "Name      Id           Version Available Source\n\
            ----------------------------------------------\n\
            Codex CLI OpenAI.Codex < 0.170  0.174.0   winget\n";
        assert_eq!(
            parse_winget_list(bounded, "OpenAI.Codex"),
            Some(("< 0.170".into(), Some("0.174.0".into())))
        );
        // A longer id that starts with the one asked for is another package.
        assert_eq!(parse_winget_list(current, "GitHub.Cop"), None);
        assert_eq!(
            parse_winget_list(
                "No installed package found matching input criteria.",
                "OpenAI.Codex"
            ),
            None
        );
    }

    #[test]
    fn winget_pins_and_upgrades() {
        let pins = "Name        Id                   Version Source Pin type\n\
            -------------------------------------------------------\n\
            Claude Code Anthropic.ClaudeCode 2.1.300 winget Pinning\n";
        assert!(winget_row(pins, "Anthropic.ClaudeCode").is_some());
        assert!(winget_row(pins, "OpenAI.Codex").is_none());
        assert!(winget_row("There are no pins configured.", "OpenAI.Codex").is_none());
        assert_eq!(
            winget_upgrade("OpenAI.Codex"),
            [
                "winget",
                "upgrade",
                "--id",
                "OpenAI.Codex",
                "--exact",
                "--source",
                "winget",
                "--silent",
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--disable-interactivity",
            ]
        );
    }

    #[test]
    fn terminals_turn_off_the_update_checks_of_agents_the_bell_updates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-installs.json");
        let center = Notifications::default();
        center.load_installs(path.clone());
        assert!(center.update_vars(&Environment::Local).is_empty());
        center.set_installs(
            &Environment::Local,
            &[Agent::Vibe, Agent::ClaudeCode, Agent::Gemini, Agent::Vibe],
        );
        let vars = center.update_vars(&Environment::Local);
        assert_eq!(
            vars,
            [
                ("DISABLE_AUTOUPDATER", "1"),
                ("VIBE_ENABLE_UPDATE_CHECKS", "false")
            ]
        );
        // A sandbox runs its host's programs; a container its own.
        let sandbox = Environment::Sandbox(Box::new(cmdterm_env::SandboxTarget::new(
            Environment::Local,
            cmdterm_env::SandboxPolicy::local(vec![], &[], true),
        )));
        assert_eq!(center.update_vars(&sandbox), vars);
        let remote = Environment::Remote(cmdterm_env::RemoteTarget::new("box"));
        assert!(center.update_vars(&remote).is_empty());

        // The next start reads them back before any check.
        let restarted = Notifications::default();
        restarted.load_installs(path);
        assert_eq!(restarted.update_vars(&Environment::Local), vars);
    }

    #[test]
    fn pinned_mise_tools_upgrade_with_bump() {
        assert_eq!(
            mise_upgrade("claude-code", Some("latest")),
            ["mise", "upgrade", "claude-code"]
        );
        assert_eq!(
            mise_upgrade("codex", Some("0.150")),
            ["mise", "upgrade", "--bump", "codex"]
        );
        assert_eq!(mise_upgrade("codex", None), ["mise", "upgrade", "codex"]);
    }

    #[test]
    fn a_newer_release_replaces_the_older_notification() {
        let center = Notifications::default();
        center.push(update("1.1.0"), false);
        center.push(update("1.1.0"), false);
        assert_eq!(center.items().len(), 1);
        center.push(update("1.2.0"), false);
        let items = center.items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].topic, update("1.2.0"));
    }

    #[test]
    fn a_newer_app_release_replaces_the_older_notification() {
        let center = Notifications::default();
        let app = |version: &str| Topic::AppUpdate {
            version: version.into(),
        };
        center.push(app("0.2.0"), false);
        center.push(update("1.1.0"), false);
        center.push(app("0.3.0"), false);
        let items = center.items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].topic, app("0.3.0"));
        assert!(items[0].topic.actionable());
    }

    #[test]
    fn a_release_to_install_by_hand_offers_no_update_button() {
        let center = Notifications::default();
        center.push(
            Topic::AppUpdate {
                version: "0.2.0".into(),
            },
            false,
        );
        let release = Topic::AppRelease {
            version: "0.3.0".into(),
        };
        center.push(release.clone(), false);
        let items = center.items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].topic, release);
        assert!(!release.actionable());
    }

    /// Serves `files` (URL path to body) over plain HTTP and returns the
    /// base URL.
    fn serve(files: Vec<(String, Vec<u8>)>) -> String {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let path = line.split(' ').nth(1).unwrap_or("/").to_owned();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) <= 2 {
                        break;
                    }
                }
                let body = files.iter().find(|(p, _)| *p == path).map(|(_, b)| b);
                let head = match body {
                    Some(body) => format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n", body.len()),
                    None => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n".to_owned(),
                };
                let _ = stream.write_all(format!("{head}connection: close\r\n\r\n").as_bytes());
                if let Some(body) = body {
                    let _ = stream.write_all(body);
                }
            }
        });
        base
    }

    #[test]
    fn auto_update_installs_a_newer_release_once() {
        use cmdterm_update::{FileEntry, Manifest, SigningKey};
        let key = SigningKey::from_seed(&[9; 64]);
        let (sha3_256, size) = cmdterm_update::hash(&b"new app"[..], std::io::sink()).unwrap();
        let manifest = Manifest {
            version: "99.0.0".into(),
            platform: "test".into(),
            files: vec![FileEntry {
                name: "app.exe".into(),
                path: "test-app.exe".into(),
                size,
                sha3_256,
            }],
        };
        let json = serde_json::to_vec(&manifest).unwrap();
        let base = serve(vec![
            (
                "/latest/download/manifest-test.json.sig".into(),
                cmdterm_update::sign(&key, &json).into_bytes(),
            ),
            ("/latest/download/manifest-test.json".into(), json),
            ("/download/v99.0.0/test-app.exe".into(), b"new app".to_vec()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let updater = AppUpdater {
            channel: Channel::new(&[base], "test", key.public(), None),
            target: Target::Replace(dir.path().to_owned()),
        };
        let center = Notifications::default();
        let wake = OnceLock::new();
        center.check_app(&updater, true, &wake);
        assert_eq!(
            std::fs::read(dir.path().join("app.exe")).unwrap(),
            b"new app"
        );
        let installed = Topic::AppUpdated {
            version: "99.0.0".into(),
        };
        assert_eq!(center.items()[0].topic, installed);

        // The old version still runs; the next check leaves it alone.
        std::fs::remove_file(dir.path().join("app.exe")).unwrap();
        center.check_app(&updater, true, &wake);
        assert!(!dir.path().join("app.exe").exists());
        assert_eq!(center.items().len(), 1);

        // Without auto_update the bell offers it; elsewhere it only tells.
        let center = Notifications::default();
        center.check_app(&updater, false, &wake);
        assert!(center.items()[0].topic.actionable());
        let notify = AppUpdater {
            target: Target::Notify,
            ..updater
        };
        let center = Notifications::default();
        center.check_app(&notify, true, &wake);
        assert_eq!(
            center.items()[0].topic,
            Topic::AppRelease {
                version: "99.0.0".into()
            }
        );
    }

    #[test]
    fn update_all_claims_every_waiting_update_once() {
        let center = Notifications::default();
        center.push(update("1.1.0"), false);
        center.push(Topic::Notice("hello".into()), false);
        center.push(
            Topic::AppUpdate {
                version: "0.3.0".into(),
            },
            false,
        );
        let jobs = center.claim(|_| true);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].1, update("1.1.0"));
        assert!(center.claim(|_| true).is_empty());
        let busy = center.items().iter().filter(|item| item.busy).count();
        assert_eq!(busy, 2);
    }

    #[test]
    fn dismissed_results_stay_away_until_a_newer_release() {
        let center = Notifications::default();
        center.push(update("1.1.0"), false);
        let id = center.items()[0].id;
        center.dismiss(id);
        center.push(update("1.1.0"), false);
        assert!(center.items().is_empty());
        center.push(update("1.2.0"), false);
        assert_eq!(center.items().len(), 1);
    }

    #[test]
    fn notices_arrive_read_and_the_list_is_bounded() {
        let center = Notifications::default();
        assert!(!center.changed());
        for i in 0..MAX_NOTIFICATIONS + 5 {
            center.push(Topic::Notice(format!("notice {i}")), true);
        }
        assert!(center.changed());
        assert!(!center.changed());
        let items = center.items();
        assert_eq!(items.len(), MAX_NOTIFICATIONS);
        assert_eq!(
            items[0].topic,
            Topic::Notice(format!("notice {}", MAX_NOTIFICATIONS + 4))
        );
        assert_eq!(center.unread(), 0);
        center.push(update("1.1.0"), false);
        assert_eq!(center.unread(), 1);
        center.mark_all_read();
        assert_eq!(center.unread(), 0);
        center.clear();
        assert!(center.items().is_empty());
    }

    #[test]
    fn outdated_integrations_of_several_agents_count_once_as_unread() {
        let center = Notifications::default();
        let outdated = |agent| Topic::IntegrationOutdated {
            agent,
            env: Environment::Local,
        };
        center.push(outdated(Agent::ClaudeCode), false);
        assert_eq!(center.unread(), 1);
        center.push(outdated(Agent::Codex), false);
        center.push(outdated(Agent::Pi), false);
        // One card in the list, so one in the badge.
        assert_eq!(center.unread(), 1);
        center.push(Topic::Notice("hello".to_owned()), false);
        assert_eq!(center.unread(), 2);
        center.mark_all_read();
        assert_eq!(center.unread(), 0);
    }
}
