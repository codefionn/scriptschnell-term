//! The projects a remote machine shares with its clients.
//!
//! A client opens a channel whose program is [`PROGRAM`]. The server runs no
//! process for it: it answers with the repositories in its own
//! scriptschnell-term `state.json` as one JSON array ([`SharedProject`]) and
//! exits with 0. Only repositories on the machine itself count, not those the
//! machine reaches over SSH or on other remote machines, so two machines that
//! show each other's projects do not show them back in a loop.
//!
//! The app shows the projects of the machines it is told to in its sidebar,
//! next to its own, so switching to a worktree on another machine is the same
//! as switching to a local one.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cmdterm_env::{Environment, HostedSandbox, ProjectVars};
use serde::{Deserialize, Serialize};

use crate::exec::{Channel, Outbox};
use crate::proto::Msg;

/// The program name that asks for the list.
pub const PROGRAM: &str = "cmdterm-remote:projects";

/// The program name that hands a [`Call`], JSON on its input, to the app that
/// serves, and prints the [`Answer`] as JSON.
pub const CALL_PROGRAM: &str = "cmdterm-remote:project-call";

/// One repository on the serving machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedProject {
    pub name: String,
    /// The main worktree's root on the serving machine.
    pub root: PathBuf,
    /// `git`, `mercurial` or `jujutsu`, as `state.json` names it.
    pub vcs: String,
    /// The project's settings, which follow it to every device. `None` from
    /// a server that does not keep them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<ProjectConfig>,
    /// The settings of the desktop that shares the project which apply to
    /// it on every device. `None` from a server without an app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineSettings>,
    /// The names of the project's environment variables, from a desktop with
    /// [`MachineSettings::own_settings`]. Their values stay there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<String>,
    /// Where the desktop runs each worktree it opened: `host`,
    /// `devcontainer` or `sandbox`. A device starts with the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtimes: Vec<(PathBuf, String)>,
}

/// The settings of a desktop that apply to the projects it shares, in place
/// of those of the device that shows them. Named as in `settings.json`.
///
/// What the device itself allows agents to do without asking (the modes of
/// its guards) is not among them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineSettings {
    /// `host`, `devcontainer` or `sandbox`, for worktrees of projects
    /// without a runtime of their own.
    pub default_runtime: String,
    pub jj: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_engine: Option<String>,
    pub sandbox: MachineSandbox,
    /// The desktop's app runs commands of other devices in the sandboxes it
    /// gives its own terminals ([`ProjectHost::sandbox`]).
    pub own_sandboxes: bool,
    /// The desktop keeps everything else of the project too: its compute
    /// environments, which it connects to itself, its variables and the
    /// guarded requests it allows or blocks for good. Its app answers
    /// [`CALL_PROGRAM`].
    pub own_settings: bool,
}

/// The sandbox settings of a [`MachineSettings`]. Paths are on that machine:
/// absolute, or starting with `~/` in its home directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineSandbox {
    pub network: bool,
    pub restrict_network: bool,
    pub allowed_hosts: Vec<String>,
    pub writable: Vec<String>,
    pub hidden: Vec<String>,
    pub pass_env: Vec<String>,
    pub memory_percent: u8,
}

impl Default for MachineSettings {
    fn default() -> Self {
        Self {
            default_runtime: "sandbox".into(),
            jj: false,
            container_engine: None,
            sandbox: MachineSandbox::default(),
            own_sandboxes: false,
            own_settings: false,
        }
    }
}

impl Default for MachineSandbox {
    fn default() -> Self {
        Self {
            network: true,
            restrict_network: true,
            allowed_hosts: Vec::new(),
            writable: Vec::new(),
            hidden: Vec::new(),
            pass_env: Vec::new(),
            memory_percent: cmdterm_env::cpu::DEFAULT_MEMORY_PERCENT,
        }
    }
}

impl MachineSettings {
    /// Checks the settings another machine sent.
    pub fn check(&self) -> Result<(), String> {
        let sandbox = &self.sandbox;
        if !known_runtime(&self.default_runtime) {
            return Err("unknown runtime".into());
        }
        if !(self.container_engine.as_deref()).is_none_or(|e| line(e) && !e.starts_with('-')) {
            return Err("the container engine is not valid".into());
        }
        for list in [
            &sandbox.allowed_hosts,
            &sandbox.writable,
            &sandbox.hidden,
            &sandbox.pass_env,
        ] {
            if list.len() > MAX_ENTRIES || !list.iter().all(|entry| line(entry)) {
                return Err("a list of the sandbox is not valid".into());
            }
        }
        if !(10..=100).contains(&sandbox.memory_percent) {
            return Err("the memory of the sandbox is not valid".into());
        }
        Ok(())
    }
}

/// Most entries a list of a [`MachineSandbox`] may have.
const MAX_ENTRIES: usize = 4096;

fn line(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control)
}

fn known_runtime(name: &str) -> bool {
    matches!(name, "host" | "devcontainer" | "sandbox")
}

/// The settings of a project that belong to the machine it is on, so every
/// device of its owner works with the same ones. Named as in `state.json`.
///
/// The values of variables are not among them. Compute environments and the
/// guarded requests allowed or blocked for good are, from a desktop with
/// [`MachineSettings::own_settings`]: they apply on that desktop, which
/// connects to the environments and runs the sandboxes, never on the device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    /// `host`, `devcontainer` or `sandbox`; `None` follows the device's setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jj: Option<bool>,
    /// The branch or revision reviews compare against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Folders on the machine the project's sandboxes may write.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub writable: Vec<String>,
    /// Folders on the machine the project's sandboxes may read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub readable: Vec<String>,
    /// Whether its sandboxes may start containers and VMs. `None` is yes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested: Option<bool>,
    /// `None` from a side that does not keep them on the project's machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute: Option<Vec<SharedCompute>>,
    /// `None` as for `compute`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<Answers>,
}

/// A compute environment of a project, as the desktop that shares the
/// project reaches it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedCompute {
    pub name: String,
    /// A project location, read on that desktop.
    pub location: String,
    /// As `state.json` names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
}

/// The guarded requests of a project's sandboxes that pass or are refused
/// without a question, as pairs of a guard and a host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answers {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<(String, String)>,
}

/// Most folders a list of a [`ProjectConfig`] may have.
const MAX_FOLDERS: usize = 256;

impl ProjectConfig {
    /// Checks a configuration from another machine. The base ends up among
    /// the arguments of git, so it must not look like an option.
    pub fn check(&self) -> Result<(), String> {
        if (self.runtime.as_deref()).is_some_and(|runtime| !known_runtime(runtime)) {
            return Err("unknown runtime".into());
        }
        if (self.base.as_deref()).is_some_and(|base| !line(base) || base.starts_with('-')) {
            return Err("the base is no branch or revision".into());
        }
        for list in [&self.writable, &self.readable] {
            if list.len() > MAX_FOLDERS || !list.iter().all(|folder| line(folder)) {
                return Err("a folder of the sandbox is not valid".into());
            }
        }
        for entry in self.compute.iter().flatten() {
            let shell = entry.shell.as_deref();
            if !line(&entry.name)
                || !line(&entry.location)
                || !shell.is_none_or(|shell| matches!(shell, "bash" | "pwsh" | "powershell"))
            {
                return Err("a compute environment is not valid".into());
            }
        }
        if self.compute.as_ref().is_some_and(|c| c.len() > MAX_FOLDERS) {
            return Err("there are too many compute environments".into());
        }
        if let Some(Answers { allowed, blocked }) = &self.answers {
            for list in [allowed, blocked] {
                if list.len() > MAX_ENTRIES || !list.iter().all(|(g, h)| line(g) && line(h)) {
                    return Err("an allowed or blocked request is not valid".into());
                }
            }
        }
        Ok(())
    }

    /// The settings of `project`, an entry of `state.json`.
    fn of_state(project: &serde_json::Value) -> Self {
        let text = |key: &str| Some(project.get(key)?.as_str()?.to_owned());
        let sandbox = project.get("sandbox");
        let folders = |key: &str| {
            (sandbox.and_then(|s| s.get(key)?.as_array()))
                .into_iter()
                .flatten()
                .filter_map(|folder| Some(folder.as_str()?.to_owned()))
                .collect()
        };
        Self {
            runtime: text("runtime"),
            jj: project.get("jj").and_then(serde_json::Value::as_bool),
            base: text("base"),
            writable: folders("writable"),
            readable: folders("readable"),
            nested: (sandbox.and_then(|s| s.get("nested")?.as_bool())).filter(|nested| !nested),
            // Only an app can do something with these, see `ProjectHost`.
            compute: None,
            answers: None,
        }
    }
}

/// The repositories on this machine in `state`, a scriptschnell-term
/// `state.json`. A missing or unreadable file shares nothing.
pub fn list(state: &Path) -> Vec<SharedProject> {
    let Ok(bytes) = std::fs::read(state) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(projects) = value.get("projects").and_then(|p| p.as_array()) else {
        return Vec::new();
    };
    projects
        .iter()
        .filter(|project| {
            // `state.json` leaves `env` out for this machine in older files.
            project
                .get("env")
                .is_none_or(|env| env.get("kind").and_then(|k| k.as_str()) == Some("local"))
        })
        .filter_map(|project| {
            Some(SharedProject {
                name: project.get("name")?.as_str()?.to_owned(),
                root: PathBuf::from(project.get("root")?.as_str()?),
                // Global sessions have no repository.
                vcs: project.get("vcs")?.as_str()?.to_owned(),
                config: Some(ProjectConfig::of_state(project)),
                machine: None,
                vars: Vec::new(),
                runtimes: Vec::new(),
            })
        })
        .collect()
}

/// Where a desktop that serves from the app keeps its projects: the app's
/// own list, so a project a paired machine adds shows in its sidebar too.
pub trait ProjectHost: Send + Sync {
    fn list(&self) -> Vec<SharedProject>;
    /// Adds `project`, checked by [`check`]. Adding one that is there
    /// already is no error.
    fn add(&self, project: SharedProject) -> Result<(), String>;
    /// Removes the project at `root`. Returns whether there was one.
    fn remove(&self, root: &Path) -> Result<bool, String>;
    /// Gives the project at `root` the settings `config`, checked by
    /// [`ProjectConfig::check`]. Returns whether there is one.
    fn configure(&self, root: &Path, config: ProjectConfig) -> Result<bool, String>;
    /// The sandbox the app gives a terminal of its own in the worktree
    /// `ask` names. May take a while; called on a thread of its own.
    fn sandbox(&self, ask: &HostedSandbox) -> Result<HostedRun, String> {
        let _ = ask;
        Err("this server starts no sandboxes of its own".into())
    }
    /// The variables the app gives a terminal of its own in the worktree
    /// `ask` names. Called on a thread of its own.
    fn vars(&self, ask: &ProjectVars) -> Result<Vec<(String, String)>, String> {
        let _ = ask;
        Ok(Vec::new())
    }
    /// Does what `call` asks for. May take as long as the command it runs;
    /// called on a thread of its own. `gone` is set once the client left.
    fn call(&self, call: Call, gone: &AtomicBool) -> Result<Answer, String> {
        let _ = (call, gone);
        Err("this server keeps no project settings of an app".into())
    }
}

/// What a device asks the app of a project's desktop to do, see
/// [`CALL_PROGRAM`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Call {
    /// The project's root on that desktop.
    pub project: PathBuf,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    SetVar {
        name: String,
        value: String,
    },
    RemoveVar {
        name: String,
    },
    /// The machine of the compute environment `name` and what it has.
    Place {
        name: String,
    },
    /// A `/v1/compute` request of a terminal on the device.
    Compute {
        worktree: PathBuf,
        side: Side,
        method: String,
        /// With its query.
        path: String,
        body: String,
    },
}

/// Where on the project's desktop a terminal of a device runs, for its side
/// of a copy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Host,
    /// The sandbox [`ProjectHost::sandbox`] gives.
    Sandbox,
    /// A devcontainer there, seen from the desktop.
    Container(Environment),
}

/// The HTTP answer to an [`Action::Compute`], and for the others its status
/// and a JSON body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub status: u16,
    /// The body is plain text, not JSON.
    #[serde(default)]
    pub text: bool,
    pub body: String,
    /// The exit status of a command whose output is the body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<String>,
}

/// A sandbox of the serving app for one command, see
/// [`ProjectHost::sandbox`].
pub struct HostedRun {
    pub env: Environment,
    /// What the command needs as long as it runs, such as copies of agents'
    /// settings. Dropped once it ended.
    pub keep: crate::exec::Keep,
    /// The app's questions, and the scope of the project's among them.
    pub questions: Option<(std::sync::Arc<cmdterm_env::Approvals>, String)>,
}

/// The projects clients added on a server, per account:
/// `remote-projects.json` in the state directory.
pub struct Registry {
    path: PathBuf,
}

type Lists = std::collections::BTreeMap<String, Vec<SharedProject>>;

static REGISTRY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Registry {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn load(&self) -> Lists {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, lists: &Lists) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(lists).map_err(io::Error::other)?;
        crate::accounts::write_private(&self.path, &bytes)
    }

    /// The projects of `owner`.
    pub fn list(&self, owner: &str) -> Vec<SharedProject> {
        let mut list = self.load().remove(owner).unwrap_or_default();
        for project in &mut list {
            // Tells the client that this server keeps settings.
            project.config.get_or_insert_default();
        }
        list
    }

    /// Gives the project of `owner` at `root` new settings. Returns whether
    /// there is one.
    pub fn configure(&self, owner: &str, root: &Path, config: ProjectConfig) -> io::Result<bool> {
        let _lock = REGISTRY_LOCK.lock().unwrap();
        let mut lists = self.load();
        let Some(project) =
            (lists.get_mut(owner)).and_then(|list| list.iter_mut().find(|p| p.root == root))
        else {
            return Ok(false);
        };
        project.config = Some(config);
        self.save(&lists)?;
        Ok(true)
    }

    pub fn add(&self, owner: &str, project: SharedProject) -> io::Result<()> {
        let _lock = REGISTRY_LOCK.lock().unwrap();
        let mut lists = self.load();
        let list = lists.entry(owner.to_owned()).or_default();
        if list.iter().any(|p| p.root == project.root) {
            return Ok(());
        }
        list.push(project);
        self.save(&lists)
    }

    pub fn remove(&self, owner: &str, root: &Path) -> io::Result<bool> {
        let _lock = REGISTRY_LOCK.lock().unwrap();
        let mut lists = self.load();
        let Some(list) = lists.get_mut(owner) else {
            return Ok(false);
        };
        let before = list.len();
        list.retain(|p| p.root != root);
        let removed = list.len() != before;
        if list.is_empty() {
            lists.remove(owner);
        }
        if removed {
            self.save(&lists)?;
        }
        Ok(removed)
    }
}

/// Checks a project a client wants to add: a known VCS, a name of one line,
/// and a folder that exists on this machine. `~/` becomes the home folder.
pub fn check(name: &str, root: &str, vcs: &str) -> Result<SharedProject, String> {
    if !matches!(vcs, "git" | "mercurial" | "jujutsu") {
        return Err(format!("unknown version control {vcs}"));
    }
    let root = match root.strip_prefix("~/").or((root == "~").then_some("")) {
        Some(rest) => {
            let home = std::env::var_os("HOME").ok_or("this machine has no home folder")?;
            PathBuf::from(home).join(rest)
        }
        None => PathBuf::from(root),
    };
    if !root.is_absolute() {
        return Err("the folder must be an absolute path or start with ~/".into());
    }
    if !root.is_dir() {
        return Err(format!("{} is no folder here", root.display()));
    }
    let name = crate::accounts::clean_name(name);
    let name = if name.is_empty() {
        root.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        name
    };
    Ok(SharedProject {
        name,
        root,
        vcs: vcs.to_owned(),
        config: Some(ProjectConfig::default()),
        machine: None,
        vars: Vec::new(),
        runtimes: Vec::new(),
    })
}

/// Adds a project on the remote machine `env`, under this machine's
/// account there, so every device of the same person lists it.
pub fn add(env: &Environment, project: &SharedProject, timeout: Duration) -> io::Result<()> {
    let root = project.root.to_string_lossy();
    run(env, &["add", &project.name, &root, &project.vcs], timeout)
}

/// Removes the project at `root` from the remote machine `env`'s list.
pub fn remove(env: &Environment, root: &Path, timeout: Duration) -> io::Result<()> {
    run(env, &["remove", &root.to_string_lossy()], timeout)
}

/// Gives the project at `root` on the remote machine `env` new settings.
pub fn configure(
    env: &Environment,
    root: &Path,
    config: &ProjectConfig,
    timeout: Duration,
) -> io::Result<()> {
    let config = serde_json::to_string(config).map_err(io::Error::other)?;
    run(
        env,
        &["configure", &root.to_string_lossy(), &config],
        timeout,
    )
}

/// Longest input of a [`CALL_PROGRAM`] channel, and longest answer a client
/// takes.
const CALL_LIMIT: usize = 16 << 20;

/// The bytes of an answer per message.
const CALL_CHUNK: usize = 256 << 10;

/// Hands `call` to the app on the remote machine `env`. Gives up after
/// `timeout` or once `stop` returns true, which ends the call there too.
pub fn call(
    env: &Environment,
    call: &Call,
    timeout: Duration,
    stop: &dyn Fn() -> bool,
) -> io::Result<Answer> {
    let input = serde_json::to_vec(call).map_err(io::Error::other)?;
    let output =
        (env.command(CALL_PROGRAM)).output_bounded_with_input(input, timeout, CALL_LIMIT, stop)?;
    if output.timed_out {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "no answer in time"));
    }
    if output.code != Some(0) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(crate::sanitize_terminal_text(
            stderr.trim(),
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Channel `id` of a [`CALL_PROGRAM`] open, answered by `host`.
pub(crate) fn open_call(id: u32, host: Arc<dyn ProjectHost>, out: Outbox) -> Box<dyn Channel> {
    Box::new(Calling {
        id,
        input: Vec::new(),
        start: Some((host, out)),
        gone: Arc::default(),
    })
}

/// Reads a [`Call`] until its input ends, then runs it on a thread.
struct Calling {
    id: u32,
    input: Vec<u8>,
    start: Option<(Arc<dyn ProjectHost>, Outbox)>,
    gone: Arc<AtomicBool>,
}

impl Channel for Calling {
    fn input(&mut self, data: Vec<u8>) {
        // One that is too long is cut, and no valid call then.
        let room = CALL_LIMIT.saturating_sub(self.input.len());
        self.input.extend_from_slice(&data[..data.len().min(room)]);
    }

    fn close_input(&mut self) {
        let Some((host, out)) = self.start.take() else {
            return;
        };
        let (id, gone) = (self.id, Arc::clone(&self.gone));
        let input = std::mem::take(&mut self.input);
        std::thread::spawn(move || {
            let answer = serde_json::from_slice(&input)
                .map_err(|error| format!("no call: {error}"))
                .and_then(|call| host.call(call, &gone))
                .and_then(|answer| serde_json::to_vec(&answer).map_err(|e| e.to_string()));
            let code = match answer {
                Ok(json) => {
                    for chunk in json.chunks(CALL_CHUNK) {
                        let _ = out.send(Msg::Data(id, chunk.to_vec()));
                    }
                    0
                }
                Err(error) => {
                    let _ = out.send(Msg::Stderr(id, format!("{error}\n").into_bytes()));
                    1
                }
            };
            let _ = out.send(Msg::Exit(id, code));
        });
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        self.gone.store(true, Ordering::Release);
    }
}

fn run(env: &Environment, args: &[&str], timeout: Duration) -> io::Result<()> {
    let output = env
        .command(PROGRAM)
        .args(args.iter().copied())
        .output_within(timeout)?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(crate::sanitize_terminal_text(
        stderr.trim(),
    )))
}

/// Answers channel `id` with `projects`.
pub fn open(id: u32, projects: &[SharedProject], out: Outbox) -> Box<dyn Channel> {
    let json = serde_json::to_vec(projects).unwrap_or_else(|_| b"[]".to_vec());
    let _ = out.send(Msg::Data(id, json));
    let _ = out.send(Msg::Exit(id, 0));
    Box::new(Answered)
}

/// Asks the remote machine `env` for the projects it shares. Fails when the
/// machine is unreachable, does not answer within `timeout`, shares none,
/// or runs a server from before shared projects.
pub fn fetch(env: &Environment, timeout: Duration) -> io::Result<Vec<SharedProject>> {
    let output = env.command(PROGRAM).output_within(timeout)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(io::Error::other(if message.is_empty() {
            "the machine shares no projects".to_owned()
        } else {
            message.to_owned()
        }));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// The channel of a [`PROGRAM`] open, which has already exited.
struct Answered;

impl Channel for Answered {
    fn input(&mut self, _data: Vec<u8>) {}
    fn close_input(&mut self) {}
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn kill(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_repositories_on_this_machine_only() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        std::fs::write(
            &state,
            r#"{"version": 1, "projects": [
                {"id": 1, "name": "app", "env": {"kind": "local"}, "root": "/srv/app", "vcs": "git",
                 "base": "develop", "sandbox": {"writable": ["/srv/data"], "gui": true},
                 "allows_launches": true},
                {"id": 2, "name": "old", "root": "/srv/old", "vcs": "mercurial"},
                {"id": 3, "name": "far", "env": {"kind": "ssh", "host": "x"}, "root": "/a", "vcs": "git"},
                {"id": 4, "name": "there", "env": {"kind": "remote", "address": "b:7722"}, "root": "/b", "vcs": "git"},
                {"id": 5, "name": "Home", "env": {"kind": "local"}, "root": "/home/me"}
            ]}"#,
        )
        .unwrap();
        let names: Vec<_> = list(&state).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["app", "old"]);
        let config = ProjectConfig {
            base: Some("develop".into()),
            writable: vec!["/srv/data".into()],
            ..ProjectConfig::default()
        };
        assert_eq!(list(&state)[0].config, Some(config.clone()));
        assert!(config.check().is_ok());
        let option = ProjectConfig {
            base: Some("--output=x".into()),
            ..ProjectConfig::default()
        };
        assert!(option.check().is_err());
        assert_eq!(list(&dir.path().join("missing.json")), []);
    }
}
