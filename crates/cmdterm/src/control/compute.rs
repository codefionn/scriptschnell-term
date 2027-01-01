//! Compute environments: other machines and environments the user set up
//! for agents, in the settings (`compute` in `settings.json`) and per project
//! (`compute` of a project in `state.json`). Agents list them, list
//! their files, run commands there and copy files and folders between them
//! and their own terminal's environment:
//!
//! - `GET /v1/compute` lists the ones the terminal's project may use.
//! - `GET /v1/compute/<name>/files?path=` lists a folder there.
//! - `POST /v1/compute/<name>/exec` with `{"command": "...", "cwd": "...",
//!   "timeout": 600}` runs a command in bash there, or in PowerShell on a
//!   Windows host, and answers with its exit status and output. With
//!   `?format=text` the body is the output alone and `X-Exit-Code` the status.
//!   `command` is a line for that shell, or a list of words, which are quoted
//!   for it. The command is stopped when the client closes the connection.
//! - `POST /v1/compute/<name>/push` and `/pull` with `{"from": "...",
//!   "to": "...", "exclude": [...], "replace": false}` copy a file or folder
//!   into a folder on the other side, keeping its name.
//!
//! The terminal's side of a copy runs as a command of the terminal's own
//! environment, so a sandboxed agent copies out only what its sandbox may
//! read and copies in only where it may write. Nothing here asks the user:
//! adding an environment is the user's consent to its use.
//!
//! A project that another desktop shares uses that desktop's environments.
//! The requests of its terminals go there ([`Owner`]), so the locations, the
//! keys and the network are that desktop's, and its app answers them with
//! [`Computes::answer`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use cmdterm_env::{EnvCommand, Environment, TransferOptions, TransferSide};
use cmdterm_remote::projects::{self, Action, Answer, Call, Side};
use serde_json::{Value, json};

use super::{Control, Request, Response, Terminal, percent_decode};
use crate::state::{ComputeEnv, ComputeShell};

/// What the UI thread publishes: the environments of the settings and of
/// each project, and the ssh program the app uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComputeConfig {
    pub global: Vec<ComputeEnv>,
    pub projects: HashMap<u64, Vec<ComputeEnv>>,
    /// The desktops that keep the environments of projects they share.
    pub owners: HashMap<u64, Owner>,
    pub ssh_program: Option<String>,
}

/// Where a project lives whose desktop keeps its compute environments.
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub env: Environment,
    /// The project's root there.
    pub root: PathBuf,
}

/// The compute environments and what the app found out about them.
#[derive(Default)]
pub struct Computes(Mutex<Known>);

#[derive(Default)]
struct Known {
    config: ComputeConfig,
    /// How each environment runs commands, by location and shell setting,
    /// once found.
    shells: HashMap<String, Shell>,
    /// The memory and cores of each, by the same key, once found.
    rooms: HashMap<String, Room>,
    /// The places of environments an [`Owner`] keeps, by project and name.
    places: HashMap<(u64, String), Place>,
}

/// How long a request to an [`Owner`] may take: as long as the longest copy,
/// since the owner limits commands itself. A lost connection ends it sooner.
const OWNER_TIMEOUT: Duration = Duration::from_secs(24 * 3600);

/// How commands run in an environment, found once per location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Shell {
    Posix,
    /// PowerShell on Windows: its program (`pwsh` or `powershell`) and the
    /// home that paths starting with `~` lead to.
    PowerShell {
        program: &'static str,
        home: String,
    },
}

/// What a compute environment has for `control run` commands, 0 where
/// unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Room {
    pub ram: u64,
    pub cpus: u32,
}

/// Where a `control run --compute` command runs, as the locks count it.
#[derive(Clone, Debug)]
pub(super) struct Place {
    pub machine: String,
    pub kind: &'static str,
    pub room: Room,
}

const DEFAULT_TIMEOUT: u64 = 600;
const MAX_TIMEOUT: u64 = 7200;
/// The bytes of stdout and of stderr a command's answer keeps, its last.
const OUTPUT_LIMIT: usize = 1 << 20;
const MAX_COMMAND: usize = 64 * 1024;
const MAX_PATH: usize = 4096;
const MAX_ENTRIES: usize = 10_000;
/// How long listings and probes may take.
const QUICK: Duration = Duration::from_secs(60);
/// Longest PowerShell script for a Windows host: its shell takes 8191
/// characters on a line, and `-EncodedCommand` is 8/3 the script.
const MAX_REMOTE_SCRIPT: usize = 2900;
/// Exit status of a listing whose path is missing.
const MISSING: i32 = 4;
/// Makes PowerShell write UTF-8 and keep quiet about progress.
const PS_PRELUDE: &str = "$ProgressPreference = 'SilentlyContinue'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; $OutputEncoding = [Text.Encoding]::UTF8\n";

/// The environment's kind as `GET /v1/compute` names it.
fn kind(env: &Environment) -> &'static str {
    match env {
        Environment::Local => "local",
        Environment::Ssh(_) => "ssh",
        Environment::Remote(_) => "remote",
        Environment::Vm(_) => "vm",
        Environment::Custom(_) => "custom",
        Environment::Container(_) => "container",
        Environment::Sandbox(_) => "sandbox",
    }
}

/// The environments a terminal of project `project` may use, with their
/// scope: the project's first, then the settings' it does not shadow.
pub(super) fn visible(
    config: &ComputeConfig,
    project: Option<u64>,
) -> Vec<(ComputeEnv, &'static str)> {
    let own = project
        .and_then(|id| config.projects.get(&id))
        .map_or(&[][..], Vec::as_slice);
    let mut found: Vec<(ComputeEnv, &'static str)> =
        own.iter().map(|entry| (entry.clone(), "project")).collect();
    for entry in &config.global {
        if !own.iter().any(|mine| mine.name == entry.name) {
            found.push((entry.clone(), "global"));
        }
    }
    found
}

/// The environment and folder of `entry`, with the app's ssh program.
pub(super) fn resolve(
    entry: &ComputeEnv,
    ssh_program: Option<&str>,
) -> Option<(Environment, String)> {
    let (mut env, path) = crate::workspace::parse_location(&entry.location)?;
    if let (Environment::Ssh(target), Some(program)) = (&mut env, ssh_program) {
        target.program = Some(program.to_owned());
    }
    Some((env, path.to_string_lossy().into_owned()))
}

/// Prints the cores, the memory in bytes and the container's memory limit,
/// `max` or nothing without one.
const ROOM_POSIX: &str = r#"n=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null)
if [ -r /proc/meminfo ]; then m=$(awk '/^MemTotal:/ { printf "%.0f", $2 * 1024 }' /proc/meminfo); else m=$(sysctl -n hw.memsize 2>/dev/null); fi
echo "${n:-0} ${m:-0} $(cat /sys/fs/cgroup/memory.max 2>/dev/null)""#;

/// [`ROOM_POSIX`] in PowerShell, whose hosts have no such limit.
const ROOM_POWERSHELL: &str = "[Console]::Out.Write([string][Environment]::ProcessorCount + ' ' + (Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory)";

/// What `target` has, `None` when it did not say.
fn room(target: &Target) -> Option<Room> {
    let command = match &target.shell {
        Shell::Posix => target.env.command("sh").args(["-c", ROOM_POSIX]),
        Shell::PowerShell { program, .. } => powershell(&target.env, program, ROOM_POWERSHELL),
    };
    let out = command.output_bounded(QUICK, 4096).ok()?;
    parse_room(&String::from_utf8_lossy(&out.stdout))
}

fn parse_room(text: &str) -> Option<Room> {
    let mut words = text.split_whitespace();
    let cpus = words.next()?.parse().ok()?;
    let ram: u64 = words.next()?.parse().ok()?;
    let limit = words.next().and_then(|word| word.parse::<u64>().ok());
    Some(Room {
        ram: limit.map_or(ram, |limit| ram.min(limit)),
        cpus,
    })
}

/// `words` as a line of `shell` that runs exactly them.
fn command_line(shell: &Shell, words: &[&str]) -> String {
    let plain = |word: &str| {
        !word.is_empty()
            && (word.bytes()).all(|b| b.is_ascii_alphanumeric() || b"-_./:=+".contains(&b))
    };
    let mut line = String::new();
    for (i, word) in words.iter().enumerate() {
        if i > 0 {
            line.push(' ');
        }
        match shell {
            // A first word with `=` would be an assignment.
            Shell::Posix if plain(word) && (i > 0 || !word.contains('=')) => line.push_str(word),
            Shell::Posix => {
                line.push('\'');
                line.push_str(&word.replace('\'', "'\\''"));
                line.push('\'');
            }
            // PowerShell splits a parameter such as `-Dx.y=1` at the dot.
            Shell::PowerShell { .. }
                if plain(word)
                    && !(word.starts_with('-') && word.contains(['.', ':', '=']))
                    && (i > 0 || word.as_bytes()[0].is_ascii_alphabetic()) =>
            {
                line.push_str(word);
            }
            Shell::PowerShell { .. } => {
                if i == 0 {
                    line.push_str("& ");
                }
                line.push_str(&ps_quote(word));
            }
        }
    }
    line
}

/// `script` as PowerShell's `-EncodedCommand` takes it: base64 of UTF-16LE.
fn encoded(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `script` run by PowerShell `program` in `env`. The line works whether
/// the host's own shell is cmd or PowerShell.
fn powershell(env: &Environment, program: &str, script: &str) -> EnvCommand {
    env.command(program)
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
        .arg(encoded(&format!("{PS_PRELUDE}{script}")))
        .raw()
}

/// `value` as a PowerShell string literal.
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Whether `uname -s` printed a Windows name, as Git's or Cygwin's does.
fn windows_uname(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    ["MINGW", "MSYS", "CYGWIN", "WINDOWS"]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// Finds how `env` runs commands: as `given` says, else POSIX unless
/// `uname` is missing or names Windows and PowerShell answers.
pub(super) fn detect(env: &Environment, given: Option<ComputeShell>) -> Result<Shell, String> {
    let home = |program: &'static str| -> Option<Shell> {
        let out = powershell(env, program, "[Console]::Out.Write($HOME)")
            .output_bounded(QUICK, 64 * 1024)
            .ok()?;
        let home = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.code == Some(0) && !home.is_empty()).then_some(Shell::PowerShell { program, home })
    };
    let windows = || home("pwsh").or_else(|| home("powershell"));
    match given {
        Some(ComputeShell::Bash) => return Ok(Shell::Posix),
        Some(ComputeShell::Pwsh) => {
            return home("pwsh").ok_or_else(|| "pwsh did not answer there".to_owned());
        }
        Some(ComputeShell::Powershell) => {
            return home("powershell").ok_or_else(|| "powershell did not answer there".to_owned());
        }
        None => {}
    }
    match env {
        Environment::Local if cfg!(windows) => {
            Ok(windows().ok_or_else(|| "neither pwsh nor powershell answered".to_owned())?)
        }
        Environment::Ssh(_) | Environment::Custom(_) => {
            let out = env
                .command("uname")
                .arg("-s")
                .raw()
                .output_bounded(QUICK, 4096)
                .map_err(|error| error.to_string())?;
            let name = String::from_utf8_lossy(&out.stdout);
            if out.code == Some(0) && !name.trim().is_empty() && !windows_uname(&name) {
                return Ok(Shell::Posix);
            }
            // ssh's own status when it cannot reach or log in to the host.
            if out.code == Some(255) && matches!(env, Environment::Ssh(_)) {
                let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return Err(format!("could not reach the host: {why}"));
            }
            Ok(windows().unwrap_or(Shell::Posix))
        }
        _ => Ok(Shell::Posix),
    }
}

/// Whether `path` is absolute on Windows: `C:\`, `C:/`, `\\server` or
/// rooted.
fn windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || path.starts_with(['/', '\\'])
}

/// `path` on a Windows host: `~` becomes `home`, `/C:/x` as SSH writes it
/// becomes `C:/x`, and a relative path starts at `base` (resolved the same
/// way).
fn windows_path(home: &str, base: &str, path: &str) -> String {
    let expand = |path: &str| -> String {
        let bytes = path.as_bytes();
        if path == "~" {
            home.to_owned()
        } else if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            format!("{}\\{rest}", home.trim_end_matches(['/', '\\']))
        } else if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            path[1..].to_owned()
        } else {
            path.to_owned()
        }
    };
    let path = expand(path);
    if windows_absolute(&path) {
        return path;
    }
    let base = expand(base);
    if path.is_empty() || path == "." {
        return base;
    }
    if base.is_empty() {
        return path;
    }
    format!("{}\\{path}", base.trim_end_matches(['/', '\\']))
}

/// The folder and the name of a Windows path, without trailing separators.
fn windows_split(path: &str) -> Option<(&str, &str)> {
    let path = path.trim_end_matches(['/', '\\']);
    let at = path.rfind(['/', '\\'])?;
    let (parent, name) = (&path[..at], &path[at + 1..]);
    let parent = if parent.ends_with(':') || parent.is_empty() {
        &path[..=at]
    } else {
        parent
    };
    (!name.is_empty() && name != "." && name != "..").then_some((parent, name))
}

/// Refuses what a line for cmd or PowerShell could not carry quoted.
fn windows_safe(path: &str) -> Result<(), String> {
    if path.contains(['"', '%', '$', '`']) || path.chars().any(char::is_control) {
        return Err(format!(
            "{path}: paths on a Windows host may not hold \", %, $, a backtick or control characters"
        ));
    }
    Ok(())
}

/// `value` in double quotes for a cmd or PowerShell line, after
/// [`windows_safe`].
fn dq(value: &str) -> String {
    format!("\"{value}\"")
}

/// A path or command field of a request: a string without NUL, at most
/// `max` bytes. A missing field is `None`.
fn field<'a>(body: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, String> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.len() <= max && !text.contains('\0') => Ok(Some(text)),
        Some(Value::String(_)) => Err(format!("{key} is too long or holds a NUL byte")),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

/// The last bytes of an output as text, and whether earlier ones are gone.
fn text_of(bytes: &[u8], total: usize) -> (String, bool) {
    (
        String::from_utf8_lossy(bytes).into_owned(),
        total > bytes.len(),
    )
}

/// A compute environment a request names, ready to use.
pub(super) struct Target {
    pub entry: ComputeEnv,
    pub env: Environment,
    pub dir: String,
    pub shell: Shell,
}

/// The status for a failed copy: 404 for a missing source, 400 for a
/// refused path, 502 when the other machine could not be reached.
fn copy_error(error: &cmdterm_env::CommandError) -> u16 {
    match error {
        cmdterm_env::CommandError::Failed {
            code: Some(code), ..
        } if *code == cmdterm_env::PACK_MISSING => 404,
        cmdterm_env::CommandError::Failed {
            code: Some(255), ..
        } => 502,
        cmdterm_env::CommandError::Spawn(error)
            if error.kind() == std::io::ErrorKind::InvalidInput =>
        {
            400
        }
        _ => 500,
    }
}

impl Control {
    /// Replaces the compute environments after a change of the settings or
    /// of a project.
    pub fn publish_compute(&self, config: ComputeConfig) {
        self.computes.publish(config);
    }

    /// Notes where `token` 's terminal runs, the environment its side of a
    /// copy runs in.
    pub fn set_terminal_env(&self, token: &str, env: Environment) {
        self.lock().envs.insert(token.to_owned(), env);
    }

    /// `/v1/compute` and the paths under it.
    pub(super) fn compute(
        &self,
        token: &str,
        terminal: &Terminal,
        method: &str,
        rest: &[&str],
        request: &Request,
    ) -> Response {
        let own = || {
            (self.lock().envs.get(token).cloned()).ok_or_else(|| {
                Response::error(
                    409,
                    "the app does not know where this terminal runs; open a new terminal",
                )
            })
        };
        let Some(owner) = self.computes.owner(terminal.project_id) else {
            return self.computes.handle(
                terminal.project_id,
                &terminal.worktree,
                &|| Ok((own()?, None)),
                method,
                rest,
                request,
                &request.gone,
            );
        };
        // Only a copy has a side of its own.
        let side = match rest {
            [_, "push" | "pull"] => match own().map(|env| side_of(&env)) {
                Ok(Some(side)) => side,
                Ok(None) => {
                    return Response::error(
                        409,
                        "this terminal does not run on its project's machine; open a new terminal",
                    );
                }
                Err(response) => return response,
            },
            _ => Side::Host,
        };
        let action = Action::Compute {
            worktree: terminal.worktree.clone(),
            side,
            method: method.to_owned(),
            path: request.path.clone(),
            body: String::from_utf8_lossy(&request.body).into_owned(),
        };
        ask(&owner, action, &|| request.gone.load(Ordering::Acquire))
    }

    /// The machine of the environment `name` that `terminal` may use, as
    /// locks name it.
    pub(super) fn compute_machine(
        &self,
        terminal: &Terminal,
        name: &str,
    ) -> Result<String, Response> {
        if self.computes.owner(terminal.project_id).is_some() {
            return Ok(self.compute_place(terminal, name)?.machine);
        }
        let (_, env, _) = self.computes.entry(terminal.project_id, name)?;
        Ok(env.base().label().to_owned())
    }

    /// Where a run on the environment `name` counts, and what that machine
    /// has, which is asked once.
    pub(super) fn compute_place(&self, terminal: &Terminal, name: &str) -> Result<Place, Response> {
        let (Some(owner), Some(project)) = (
            self.computes.owner(terminal.project_id),
            terminal.project_id,
        ) else {
            return self.computes.place(terminal.project_id, name);
        };
        let key = (project, name.to_owned());
        if let Some(place) = self.computes.lock().places.get(&key) {
            return Ok(place.clone());
        }
        let name = name.to_owned();
        let response = ask(&owner, Action::Place { name }, &|| false);
        if response.status != 200 {
            return Err(response);
        }
        let found: Value = serde_json::from_slice(&response.body).unwrap_or_default();
        let machine = found["machine"].as_str().unwrap_or_default();
        let kind = found["kind"].as_str().unwrap_or_default();
        let place = Place {
            // The names are the owner's: its own machine is the one the
            // terminal is on, and its `gpu` need not be the one here.
            machine: if kind == "local" {
                terminal.machine.clone()
            } else {
                format!("{machine} via {}", terminal.machine)
            },
            kind: (["ssh", "vm", "custom", "container", "sandbox"].into_iter())
                .find(|known| *known == kind)
                .unwrap_or("remote"),
            room: Room {
                ram: found["ram"].as_u64().unwrap_or_default(),
                cpus: (found["cpus"].as_u64()).map_or(0, |cpus| cpus.min(u32::MAX.into()) as u32),
            },
        };
        if place.room != Room::default() {
            self.computes.lock().places.insert(key, place.clone());
        }
        Ok(place)
    }
}

/// Where on its project's desktop a terminal in `env` runs, `None` when it
/// runs elsewhere.
fn side_of(env: &Environment) -> Option<Side> {
    match env {
        Environment::Remote(_) => Some(Side::Host),
        Environment::Sandbox(target) if target.policy.hosted.is_some() => Some(Side::Sandbox),
        Environment::Container(target) if matches!(*target.host, Environment::Remote(_)) => {
            let mut there = target.clone();
            there.host = Box::new(Environment::Local);
            Some(Side::Container(Environment::Container(there)))
        }
        _ => None,
    }
}

/// Hands `action` to `owner` 's app. A machine that does not answer is a 502.
fn ask(owner: &Owner, action: Action, stop: &dyn Fn() -> bool) -> Response {
    let call = Call {
        project: owner.root.clone(),
        action,
    };
    match projects::call(&owner.env, &call, OWNER_TIMEOUT, stop) {
        Ok(answer) => Response {
            status: answer.status,
            kind: if answer.text {
                TEXT_KIND
            } else {
                "application/json"
            },
            body: answer.body.into_bytes(),
            // It goes into a header line.
            header: (answer.exit_code)
                .filter(|code| code.parse::<i32>().is_ok())
                .map(|code| ("X-Exit-Code", code)),
        },
        Err(error) => Response::error(
            502,
            &format!(
                "{}, which keeps this project's compute environments: {error}",
                owner.env.label()
            ),
        ),
    }
}

const TEXT_KIND: &str = "text/plain; charset=utf-8";

/// The terminal's side of a copy, with what it needs while it runs.
type OwnSide = (Environment, Option<Box<dyn std::any::Any + Send>>);

impl Computes {
    fn lock(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Takes over `config`, and forgets what it knew when that changed.
    pub fn publish(&self, config: ComputeConfig) {
        let mut known = self.lock();
        if known.config != config {
            *known = Known {
                config,
                ..Known::default()
            };
        }
    }

    /// The desktop that keeps the environments of project `project`.
    fn owner(&self, project: Option<u64>) -> Option<Owner> {
        self.lock().config.owners.get(&project?).cloned()
    }

    /// Answers a `/v1/compute` request a device sent for a terminal in
    /// `worktree` of this machine's project `project`. `own` gives where the
    /// terminal runs.
    #[expect(clippy::too_many_arguments, reason = "the parts of one request")]
    pub fn answer(
        &self,
        project: u64,
        worktree: &Path,
        own: &dyn Fn() -> Result<OwnSide, String>,
        method: &str,
        path: &str,
        body: String,
        gone: &AtomicBool,
    ) -> Answer {
        let request = Request {
            method: method.to_owned(),
            path: path.to_owned(),
            headers: Vec::new(),
            body: body.into_bytes(),
            gone: AtomicBool::new(false),
        };
        let route = path.split('?').next().unwrap_or_default();
        let rest: Option<Vec<String>> = (route.strip_prefix("/v1/compute"))
            .map(|rest| rest.split('/').filter(|part| !part.is_empty()))
            .map(|parts| parts.map(percent_decode).collect());
        let response = match rest {
            Some(rest) => self.handle(
                Some(project),
                worktree,
                &|| own().map_err(|why| Response::error(502, &why)),
                method,
                &rest.iter().map(String::as_str).collect::<Vec<_>>(),
                &request,
                gone,
            ),
            None => Response::error(404, "no such endpoint; see GET /v1/compute"),
        };
        answer_of(response)
    }

    /// The machine of the environment `name` and what it has, for a device's
    /// terminal in this machine's project `project`.
    pub fn place_answer(&self, project: u64, name: &str) -> Answer {
        answer_of(match self.place(Some(project), name) {
            Ok(place) => Response::json(
                200,
                &json!({
                    "machine": place.machine,
                    "kind": place.kind,
                    "ram": place.room.ram,
                    "cpus": place.room.cpus,
                }),
            ),
            Err(response) => response,
        })
    }

    /// A request of a terminal in `worktree` of project `project`, whose
    /// environments this machine connects to.
    #[expect(clippy::too_many_arguments, reason = "the parts of one request")]
    fn handle(
        &self,
        project: Option<u64>,
        worktree: &Path,
        own: &dyn Fn() -> Result<OwnSide, Response>,
        method: &str,
        rest: &[&str],
        request: &Request,
        gone: &AtomicBool,
    ) -> Response {
        match (method, rest) {
            ("GET", []) => self.list(project),
            ("GET", [name, "files"]) => match self.target(project, name) {
                Ok(target) => list_files(&target, &request.query("path").unwrap_or_default()),
                Err(response) => response,
            },
            ("POST", [name, "exec"]) => match self.target(project, name) {
                Ok(target) => {
                    let text = request.query("format").as_deref() == Some("text");
                    exec(&target, &request.body, text, &|| {
                        gone.load(Ordering::Acquire)
                    })
                }
                Err(response) => response,
            },
            ("POST", [name, way @ ("push" | "pull")]) => {
                let (own, _keep) = match own() {
                    Ok(own) => own,
                    Err(response) => return response,
                };
                match self.target(project, name) {
                    Ok(target) => copy(&target, &own, worktree, *way == "push", &request.body),
                    Err(response) => response,
                }
            }
            _ => Response::error(404, "no such endpoint; see GET /v1/compute"),
        }
    }

    fn list(&self, project: Option<u64>) -> Response {
        let config = self.lock().config.clone();
        let list: Vec<Value> = visible(&config, project)
            .into_iter()
            .map(|(entry, scope)| {
                let mut item = json!({
                    "name": entry.name,
                    "location": entry.location,
                    "scope": scope,
                });
                match resolve(&entry, config.ssh_program.as_deref()) {
                    Some((env, dir)) => {
                        item["kind"] = json!(kind(&env));
                        item["dir"] = json!(dir);
                    }
                    None => {
                        item["problem"] = json!(
                            "the app cannot read this location; an extension's scheme that is not loaded?"
                        );
                    }
                }
                if let Some(shell) = entry.shell {
                    item["shell"] = json!(shell);
                }
                item
            })
            .collect();
        Response::json(200, &json!({ "environments": list }))
    }

    /// Where a run on the environment `name` counts, and what that machine
    /// has, which is asked once.
    fn place(&self, project: Option<u64>, name: &str) -> Result<Place, Response> {
        let target = self.target(project, name)?;
        let key = shell_key(&target.entry);
        let known = self.lock().rooms.get(&key).copied();
        let room = known.or_else(|| {
            let found = room(&target)?;
            self.lock().rooms.insert(key, found);
            Some(found)
        });
        Ok(Place {
            machine: target.env.base().label().to_owned(),
            kind: kind(&target.env),
            room: room.unwrap_or_default(),
        })
    }

    /// The entry `name` that terminals of `project` may use, with its environment and
    /// folder.
    fn entry(
        &self,
        project: Option<u64>,
        name: &str,
    ) -> Result<(ComputeEnv, Environment, String), Response> {
        if !crate::state::valid_compute_name(name) {
            return Err(Response::error(400, "bad compute environment name"));
        }
        let config = self.lock().config.clone();
        let visible = visible(&config, project);
        let Some((entry, _)) = visible.iter().find(|(entry, _)| entry.name == name) else {
            let names: Vec<&str> = visible
                .iter()
                .map(|(entry, _)| entry.name.as_str())
                .collect();
            let message = if names.is_empty() {
                "no compute environments are set up for this project; the user adds them in the settings".to_owned()
            } else {
                format!(
                    "no compute environment {name}; there are {}",
                    names.join(", ")
                )
            };
            return Err(Response::error(404, &message));
        };
        let Some((env, dir)) = resolve(entry, config.ssh_program.as_deref()) else {
            return Err(Response::error(
                409,
                &format!(
                    "the app cannot read the location {} of {name}",
                    entry.location
                ),
            ));
        };
        Ok((entry.clone(), env, dir))
    }

    /// The environment `name` that terminals of `project` may use, with its
    /// shell.
    fn target(&self, project: Option<u64>, name: &str) -> Result<Target, Response> {
        let (entry, env, dir) = self.entry(project, name)?;
        let key = shell_key(&entry);
        let known = self.lock().shells.get(&key).cloned();
        let shell = match known {
            Some(shell) => shell,
            None => {
                let shell = detect(&env, entry.shell).map_err(|why| Response::error(502, &why))?;
                self.lock().shells.insert(key, shell.clone());
                shell
            }
        };
        Ok(Target {
            entry,
            env,
            dir,
            shell,
        })
    }
}

/// `response` as it travels to the device that asked.
fn answer_of(response: Response) -> Answer {
    Answer {
        status: response.status,
        text: response.kind == TEXT_KIND,
        body: String::from_utf8_lossy(&response.body).into_owned(),
        exit_code: response.header.map(|(_, value)| value),
    }
}

/// The key of what the app found out about `entry`'s machine.
fn shell_key(entry: &ComputeEnv) -> String {
    format!("{}\n{:?}", entry.location, entry.shell)
}

/// The `command` of an exec body as a line of `shell`, empty without one.
fn command_of(body: &Value, shell: &Shell) -> Result<String, String> {
    let Some(Value::Array(words)) = body.get("command") else {
        return Ok(field(body, "command", MAX_COMMAND)?
            .unwrap_or_default()
            .to_owned());
    };
    let words: Option<Vec<&str>> = words.iter().map(Value::as_str).collect();
    let words = words.ok_or("command must be a string or a list of strings")?;
    let line = command_line(shell, &words);
    if line.len() > MAX_COMMAND || line.contains('\0') {
        return Err("command is too long or holds a NUL byte".to_owned());
    }
    Ok(line)
}

/// `GET /v1/compute/<name>/files`: the entries of a folder, or the one
/// entry of a file, with the folder's absolute path.
fn list_files(target: &Target, path: &str) -> Response {
    if path.len() > MAX_PATH || path.contains('\0') {
        return Response::error(400, "bad path");
    }
    let command = match &target.shell {
        Shell::Posix => {
            let script = format!("{}{LIST_POSIX}", cmdterm_env::EXPAND_HOME);
            target
                .env
                .command("sh")
                .args(["-c", script.as_str(), "sh", target.dir.as_str(), path])
        }
        Shell::PowerShell { program, home } => {
            let full = windows_path(home, &target.dir, path);
            let script = LIST_POWERSHELL.replace("@PATH@", &ps_quote(&full));
            if script.len() > MAX_REMOTE_SCRIPT && !target.env.is_local() {
                return Response::error(400, "the path is too long for a Windows host");
            }
            powershell(&target.env, program, &script)
        }
    };
    let out = match command.output_bounded(QUICK, 8 << 20) {
        Ok(out) => out,
        Err(error) => return Response::error(500, &format!("could not start: {error}")),
    };
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    match out.code {
        Some(0) => {}
        Some(MISSING | 3) => return Response::error(404, &stderr),
        Some(255) if matches!(target.env, Environment::Ssh(_)) => {
            return Response::error(
                502,
                &format!("could not reach {}: {stderr}", target.entry.name),
            );
        }
        _ if out.timed_out => return Response::error(504, "the listing took too long"),
        _ => return Response::error(500, &stderr),
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let dir = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches('\r')
        .to_owned();
    let mut entries = Vec::new();
    let mut truncated = out.stdout_total > out.stdout.len();
    for line in lines {
        let line = line.trim_end_matches('\r');
        let mut parts = line.splitn(3, '\t');
        let (Some(kind), Some(size), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        let kind = match kind {
            "d" => "dir",
            "l" => "link",
            _ => "file",
        };
        let mut entry = json!({ "name": name, "type": kind });
        if let Ok(size) = size.trim().parse::<u64>() {
            entry["size"] = json!(size);
        }
        entries.push(entry);
    }
    Response::json(
        200,
        &json!({ "environment": target.entry.name, "path": dir, "entries": entries, "truncated": truncated }),
    )
}

/// Lists `$2` (relative to `$1`): its absolute folder first, then a
/// line of type, size and name per entry.
const LIST_POSIX: &str = r#"b=$(x "$1"); p=$(x "$2"); if [ -n "$b" ]; then cd -- "$b" || exit 3; fi; [ -n "$p" ] || p=.
e() { if [ -L "$1" ]; then t=l; elif [ -d "$1" ]; then t=d; else t=f; fi; s=; if [ $t = f ]; then s=$(wc -c < "$1" 2>/dev/null | tr -d ' '); fi; printf '%s\t%s\t%s\n' "$t" "$s" "$1"; }
if [ -d "$p" ]; then
  cd -- "$p" || exit 3; pwd -P
  for f in * .[!.]* ..?*; do [ -e "$f" ] || [ -L "$f" ] || continue; e "$f"; done
elif [ -e "$p" ] || [ -L "$p" ]; then
  cd -- "$(dirname -- "$p")" || exit 3; pwd -P; e "$(basename -- "$p")"
else
  echo "$p: no such file or directory" >&2; exit 4
fi"#;

/// [`LIST_POSIX`] in PowerShell, for `@PATH@`.
const LIST_POWERSHELL: &str = r#"$p = @PATH@
try { $i = Get-Item -LiteralPath $p -Force -ErrorAction Stop } catch { [Console]::Error.WriteLine($p + ': no such file or directory'); exit 4 }
if ($i.PSIsContainer) { $d = $i.FullName; $items = @(Get-ChildItem -LiteralPath $d -Force -ErrorAction SilentlyContinue) } else { $d = $i.DirectoryName; $items = @($i) }
$o = [Console]::Out
$o.Write($d + "`n")
foreach ($f in $items) {
  if ($f.LinkType) { $t = 'l' } elseif ($f.PSIsContainer) { $t = 'd' } else { $t = 'f' }
  $s = ''; if ($t -eq 'f') { $s = [string]$f.Length }
  $o.Write($t + "`t" + $s + "`t" + $f.Name + "`n")
}"#;

/// Runs `$4` in bash (sh without it) in `$2`, relative to `$1`, with
/// stderr into stdout when `$3` is 1.
const EXEC_POSIX: &str = r#"b=$(x "$1"); c=$(x "$2"); if [ -n "$b" ]; then cd -- "$b" || exit 126; fi; if [ -n "$c" ]; then cd -- "$c" || exit 126; fi; if [ "$3" = 1 ]; then exec 2>&1; fi; if command -v bash >/dev/null 2>&1; then exec bash -c "$4"; else exec sh -c "$4"; fi"#;

/// `POST /v1/compute/<name>/exec`. The command is killed once `gone` says
/// that nobody waits for its answer.
fn exec(target: &Target, body: &[u8], text: bool, gone: &dyn Fn() -> bool) -> Response {
    let body: Value = match serde_json::from_slice(body) {
        Ok(body @ Value::Object(_)) => body,
        Ok(_) => return Response::error(400, "the body is a JSON object"),
        Err(error) => return Response::error(400, &format!("body is not JSON: {error}")),
    };
    let (command, cwd) = match (
        command_of(&body, &target.shell),
        field(&body, "cwd", MAX_PATH),
    ) {
        (Ok(command), Ok(cwd)) if !command.trim().is_empty() => (command, cwd.unwrap_or_default()),
        (Err(message), _) | (_, Err(message)) => return Response::error(400, &message),
        _ => return Response::error(400, "say what to run in \"command\""),
    };
    let timeout = match body.get("timeout") {
        None | Some(Value::Null) => DEFAULT_TIMEOUT,
        Some(value) => match value.as_u64() {
            Some(secs) if (1..=MAX_TIMEOUT).contains(&secs) => secs,
            _ => {
                return Response::error(
                    400,
                    &format!("timeout is whole seconds from 1 to {MAX_TIMEOUT}"),
                );
            }
        },
    };
    let run = match &target.shell {
        Shell::Posix => {
            let script = format!("{}{EXEC_POSIX}", cmdterm_env::EXPAND_HOME);
            target.env.command("sh").args([
                "-c",
                script.as_str(),
                "sh",
                target.dir.as_str(),
                cwd,
                if text { "1" } else { "0" },
                command.as_str(),
            ])
        }
        Shell::PowerShell { program, home } => {
            let dir = windows_path(home, &target.dir, cwd);
            let script = format!(
                "try {{ Set-Location -LiteralPath {} -ErrorAction Stop }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 126 }}\n$global:LASTEXITCODE = 0\n{command}\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\nif (-not $?) {{ exit 1 }}\nexit 0",
                ps_quote(&dir)
            );
            if script.len() > MAX_REMOTE_SCRIPT && !target.env.is_local() {
                return Response::error(
                    400,
                    "the command is too long for a Windows host; push it as a .ps1 file and run that",
                );
            }
            powershell(&target.env, program, &script)
        }
    };
    let out = match run.output_bounded_unless(Duration::from_secs(timeout), OUTPUT_LIMIT, gone) {
        Ok(out) => out,
        Err(error) => return Response::error(500, &format!("could not start: {error}")),
    };
    let (stdout, stdout_cut) = text_of(&out.stdout, out.stdout_total);
    let (stderr, stderr_cut) = text_of(&out.stderr, out.stderr_total);
    if text {
        let mut merged = stdout;
        merged.push_str(&stderr);
        if out.timed_out {
            merged.push_str(&format!("\ncontrol: stopped after {timeout} seconds\n"));
        }
        // 124 as timeout(1) says it; a command a signal ended has none.
        let code = match (out.timed_out, out.code) {
            (true, _) => 124,
            (false, Some(code)) => code,
            (false, None) => 255,
        };
        return Response::text(200, merged).with_header("X-Exit-Code", code.to_string());
    }
    Response::json(
        200,
        &json!({
            "environment": target.entry.name,
            "exit_code": out.code,
            "timed_out": out.timed_out,
            "stdout": stdout,
            "stderr": stderr,
            "stdout_bytes": out.stdout_total,
            "stderr_bytes": out.stderr_total,
            "truncated": stdout_cut || stderr_cut,
        }),
    )
}

/// `POST /v1/compute/<name>/push` (`push` is true) and `/pull`: copies
/// between `own`, where the terminal runs, and the target.
fn copy(target: &Target, own: &Environment, worktree: &Path, push: bool, body: &[u8]) -> Response {
    let body: Value = match serde_json::from_slice(body) {
        Ok(body @ Value::Object(_)) => body,
        Ok(_) => return Response::error(400, "the body is a JSON object"),
        Err(error) => return Response::error(400, &format!("body is not JSON: {error}")),
    };
    let (from, to) = match (field(&body, "from", MAX_PATH), field(&body, "to", MAX_PATH)) {
        (Ok(Some(from)), Ok(to)) if !from.is_empty() => (from, to.unwrap_or(".")),
        (Err(message), _) | (_, Err(message)) => return Response::error(400, &message),
        _ => return Response::error(400, "say what to copy in \"from\""),
    };
    let exclude: Vec<String> = match body.get("exclude") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) if items.len() <= 64 => {
            let patterns: Option<Vec<String>> = items
                .iter()
                .map(|item| {
                    item.as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.contains('\0'))
                        .map(str::to_owned)
                })
                .collect();
            match patterns {
                Some(patterns) => patterns,
                None => return Response::error(400, "exclude is a list of non-empty patterns"),
            }
        }
        Some(_) => return Response::error(400, "exclude is a list of at most 64 patterns"),
    };
    let replace = body
        .get("replace")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // A devcontainer sees the worktree at a path of its own, so relative
    // paths there start in the command's own folder.
    let worktree = worktree.to_string_lossy();
    let own_base = match own {
        Environment::Container(_) => None,
        _ => Some(worktree.as_ref()),
    };
    let own_side = TransferSide {
        env: own,
        base: own_base,
    };
    let result = match &target.shell {
        Shell::Posix => {
            let theirs = TransferSide {
                env: &target.env,
                base: Some(target.dir.as_str()),
            };
            let options = TransferOptions { exclude, replace };
            if push {
                cmdterm_env::transfer(own_side, from, theirs, to, &options)
            } else {
                cmdterm_env::transfer(theirs, from, own_side, to, &options)
            }
        }
        Shell::PowerShell { program, home } => {
            match windows_copy(
                target, program, home, own_side, push, from, to, &exclude, replace,
            ) {
                Ok(result) => result,
                Err(response) => return response,
            }
        }
    };
    match result {
        Ok(()) => Response::json(
            200,
            &json!({
                "environment": target.entry.name,
                "direction": if push { "push" } else { "pull" },
                "copied": cmdterm_env::copied_name(from.trim_end_matches('\\')),
                "from": from,
                "to": to,
            }),
        ),
        Err(error) => Response::error(copy_error(&error), &error.to_string()),
    }
}

/// A copy to or from a Windows host: Windows' own `tar` there, run from a line
/// cmd and PowerShell read alike, after PowerShell checked the source or
/// made the destination.
#[allow(clippy::too_many_arguments)]
fn windows_copy(
    target: &Target,
    program: &str,
    home: &str,
    own: TransferSide<'_>,
    push: bool,
    from: &str,
    to: &str,
    exclude: &[String],
    replace: bool,
) -> Result<Result<(), cmdterm_env::CommandError>, Response> {
    let bad = |message: String| Response::error(400, &message);
    let prepare = |script: String| -> Result<(), Response> {
        let out = powershell(&target.env, program, &script)
            .output_bounded(QUICK, 64 * 1024)
            .map_err(|error| Response::error(500, &format!("could not start: {error}")))?;
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        match out.code {
            Some(0) => Ok(()),
            Some(3) => Err(Response::error(404, &why)),
            _ => Err(Response::error(500, &why)),
        }
    };
    if push {
        let dest = windows_path(home, &target.dir, to);
        windows_safe(&dest).map_err(bad)?;
        let mut script = format!("[void][IO.Directory]::CreateDirectory({})", ps_quote(&dest));
        if replace {
            let Some(name) = cmdterm_env::copied_name(from) else {
                return Err(bad(format!(
                    "{from} has no name of its own; name the folder itself"
                )));
            };
            script.push_str(&format!(
                "\n$t = Join-Path {} {}\nif (Test-Path -LiteralPath $t) {{ Remove-Item -LiteralPath $t -Recurse -Force }}",
                ps_quote(&dest),
                ps_quote(name)
            ));
        }
        prepare(script)?;
        let pack = cmdterm_env::pack_command(own, from, exclude);
        let unpack = target
            .env
            .command("tar")
            .args(["-xf", "-", "-C"])
            .arg(dq(&dest))
            .raw();
        Ok(pack.and_then(|pack| cmdterm_env::pipe_commands(&pack, &unpack)))
    } else {
        let source = windows_path(home, &target.dir, from);
        windows_safe(&source).map_err(bad)?;
        let Some((parent, name)) = windows_split(&source) else {
            return Err(bad(format!(
                "{from} has no name of its own; name the folder itself"
            )));
        };
        for pattern in exclude {
            windows_safe(pattern).map_err(bad)?;
        }
        prepare(format!(
            "if (-not (Test-Path -LiteralPath {0})) {{ [Console]::Error.WriteLine({0} + ': no such file or directory'); exit 3 }}",
            ps_quote(&source)
        ))?;
        let mut pack = target.env.command("tar");
        for pattern in exclude {
            pack = pack.arg("--exclude").arg(dq(pattern));
        }
        let pack = pack
            .args(["-cf", "-", "-C"])
            .arg(dq(parent))
            .arg(dq(name))
            .raw();
        let unpack = cmdterm_env::unpack_command(own, to, replace.then_some(name));
        Ok(unpack.and_then(|unpack| cmdterm_env::pipe_commands(&pack, &unpack)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_expand_the_home_and_start_at_the_folder() {
        let home = "C:\\Users\\me";
        assert_eq!(windows_path(home, "~", ""), "C:\\Users\\me");
        assert_eq!(
            windows_path(home, "~/work", "src"),
            "C:\\Users\\me\\work\\src"
        );
        assert_eq!(windows_path(home, "/C:/work", "a/b"), "C:/work\\a/b");
        assert_eq!(windows_path(home, "~", "D:\\x"), "D:\\x");
        assert_eq!(windows_path(home, "~", "~/y"), "C:\\Users\\me\\y");
        assert_eq!(windows_path(home, "C:\\w", "."), "C:\\w");
        assert_eq!(windows_split("C:\\w\\proj\\"), Some(("C:\\w", "proj")));
        assert_eq!(windows_split("C:\\proj"), Some(("C:\\", "proj")));
        assert_eq!(windows_split("C:\\"), None);
        assert!(windows_safe("C:\\a b\\c").is_ok());
        assert!(windows_safe("C:\\%TEMP%").is_err());
        assert!(windows_safe("$env:x").is_err());
        assert!(windows_uname("MINGW64_NT-10.0-19045"));
        assert!(!windows_uname("Linux"));
    }

    #[test]
    fn powershell_lines_carry_the_script_encoded() {
        let line = powershell(&Environment::ssh("win"), "pwsh", "exit 3");
        let debug = format!("{line:?}");
        assert!(debug.contains("-EncodedCommand"), "{debug}");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded("é'x"))
            .unwrap();
        let units: Vec<u16> = decoded
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "é'x");
        assert_eq!(ps_quote("it's"), "'it''s'");
    }

    #[test]
    fn words_become_a_line_that_runs_exactly_them() {
        let posix = |words: &[&str]| command_line(&Shell::Posix, words);
        assert_eq!(posix(&["cargo", "test", "-p", "x"]), "cargo test -p x");
        assert_eq!(
            posix(&["sh", "-c", "echo 'a b'; exit 3", ""]),
            r"sh -c 'echo '\''a b'\''; exit 3' ''"
        );
        assert_eq!(posix(&["A=1", "B=2"]), "'A=1' B=2");
        let shell = Shell::PowerShell {
            program: "pwsh",
            home: "C:\\Users\\me".into(),
        };
        let pwsh = |words: &[&str]| command_line(&shell, words);
        assert_eq!(pwsh(&["dotnet", "test", "-v"]), "dotnet test -v");
        assert_eq!(
            pwsh(&["C:\\my tools\\x.exe", "it's", "-Dx.y=1"]),
            "& 'C:\\my tools\\x.exe' 'it''s' '-Dx.y=1'"
        );
    }

    #[test]
    fn a_containers_memory_limit_counts_as_its_memory() {
        let room = |ram, cpus| Some(Room { ram, cpus });
        assert_eq!(parse_room("8 1000 max\n"), room(1000, 8));
        assert_eq!(parse_room("8 1000 400\n"), room(400, 8));
        assert_eq!(parse_room("8 1000"), room(1000, 8));
        assert_eq!(parse_room("sh: not found"), None);
    }

    #[test]
    fn projects_shadow_global_environments_of_the_same_name() {
        let env = |name: &str, location: &str| ComputeEnv {
            name: name.into(),
            location: location.into(),
            shell: None,
        };
        let config = ComputeConfig {
            global: vec![env("gpu", "gpu:~"), env("ci", "ci:~")],
            projects: HashMap::from([(1, vec![env("gpu", "big-gpu:~/w")])]),
            ..ComputeConfig::default()
        };
        let names = |project| -> Vec<(String, String, &'static str)> {
            visible(&config, project)
                .into_iter()
                .map(|(entry, scope)| (entry.name, entry.location, scope))
                .collect()
        };
        assert_eq!(
            names(Some(1)),
            [
                ("gpu".into(), "big-gpu:~/w".into(), "project"),
                ("ci".into(), "ci:~".into(), "global"),
            ]
        );
        assert_eq!(names(Some(2)).len(), 2);
        assert_eq!(names(None)[0].1, "gpu:~");
    }
}
