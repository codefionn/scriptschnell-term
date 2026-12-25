//! Sandboxes on scriptschnell-term servers that keep their secrets
//! themselves (`cmdterm_remote::sandboxes`).
//!
//! The app asks the server of a remote project for a sandbox before the
//! first terminal starts, off the UI thread, with what the local proxy
//! would get: the allowed hosts, guards, blocked hosts, the agents'
//! logins, and the rules of the extensions the user turned on for that
//! machine whose manifest says `server = true`. The server answers with
//! its own proxy, and the sandbox there reaches the network through it
//! alone. Real secrets stay on the server; this machine sends extensions'
//! secrets once, as it would hand them to its own proxy, and never reads
//! the server's back.
//!
//! None of this applies to projects a desktop's app shares when it starts
//! their sandboxes itself (`Project::owner_sandboxes`): commands there run
//! in the sandbox that app gives its own terminals, with its settings,
//! logins and extensions, and only its questions come here.
//!
//! A server without the service, or one that fails, gets the sandbox
//! remote projects had before: the server's whole network and no proxy.
//!
//! Guards there ask here: one relay per server streams the questions of
//! its sandboxes into [`Approvals`], so the approval overlay shows them as
//! it shows this machine's, and sends the answers back.
//!
//! Commits and tags signed in those sandboxes are signed here, with this
//! machine's gpg or ssh-keygen and the user's keys: the relay tells the
//! server that it signs, takes the server's [`cmdterm_env::SignJob`]s,
//! asks under this machine's `cmdterm.git-sign` guard and sends the
//! signature back. The relay connects again after the connection drops,
//! so signatures that waited while this machine was offline are made once
//! it is back. Terminals on the server's own host ask for the same, and
//! for the server's filtering SSH agent, with [`forwards`]; the relay
//! answers that agent's requests from this machine's SSH agent after
//! asking under `cmdterm.ssh-agent`.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use cmdterm_env::{
    Approvals, Environment, GuardKind, GuardMode, GuardRule, SandboxPolicy, SignOutput,
};
use cmdterm_remote::sandboxes::{
    AgentAnswer, Answer, BlocklistSpec, Capabilities, CredentialFile, EVENTS, Event, Forwards,
    Hello, LoginVar, RuleSecret, SandboxGrant, SandboxRequest, Signed, WireAgent, WireApproval,
    WireSign,
};

use crate::agents::Agent;
use crate::ext::SandboxRules;
use crate::state::{Project, SandboxSettings};

/// Where a remote project's sandbox stands.
pub(crate) enum RemotePhase {
    /// The server is asked; terminals of `waiting` show `log`.
    Preparing {
        log: PathBuf,
        waiting: Vec<PathBuf>,
        request: u64,
    },
    Ready {
        grant: Box<SandboxGrant>,
        request: u64,
    },
    /// The server has no sandbox service, or it failed: sandboxes there
    /// run as before, without a proxy.
    Fallback {
        request: u64,
        /// The server could not be reached, so it is asked again once it
        /// can be.
        offline: bool,
    },
}

/// The address of the scriptschnell-term server that runs `env` on its own
/// host, whose sandboxes the server's proxy can serve. `None` for every
/// other environment, VMs on a server among them.
pub(crate) fn server_of(env: &Environment) -> Option<&str> {
    match env {
        Environment::Remote(target) if target.vm.is_none() => Some(&target.address),
        _ => None,
    }
}

/// The rules of the extensions `settings` turns on for `address`.
pub(crate) fn enabled(settings: &crate::state::Settings, address: &str) -> Vec<String> {
    (settings.remote.sandbox_extensions.get(address))
        .cloned()
        .unwrap_or_default()
}

/// What the server's proxy needs for sandboxes of `project`, see the
/// module docs. `settings` are this machine's; a project a desktop shares
/// takes that desktop's in their place. `None` when sandboxes there have no network, which needs
/// no proxy.
pub(crate) fn request(
    settings: &SandboxSettings,
    rules: &SandboxRules,
    project: &Project,
) -> Option<SandboxRequest> {
    let settings = &*project.sandbox_settings(settings);
    if !settings.network {
        return None;
    }
    let restricted = settings.restrict_network;
    let mut logins = Vec::new();
    let mut credential_files: Vec<CredentialFile> = Vec::new();
    let mut login_vars = Vec::new();
    let mut home_writable = Vec::new();
    let mut home_read_only = Vec::new();
    for agent in Agent::all() {
        home_writable.extend(agent.sandbox_writable().iter().map(|p| (*p).to_owned()));
        home_read_only.extend(agent.sandbox_read_only().iter().map(|p| (*p).to_owned()));
        let Some(login) = agent.sandbox_login() else {
            continue;
        };
        let hosts = login.rule.hosts();
        for var in agent.login_vars() {
            login_vars.push(LoginVar {
                var: (*var).to_owned(),
                hosts: hosts.clone(),
            });
        }
        credential_files.extend(login.files);
        logins.push(login.rule);
    }
    // The settings' and the extensions' home paths, which the server finds
    // in its own home. Paths elsewhere on this machine mean nothing there.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let relative = |path: &String| home_relative(path, home.as_deref());
    let mut home_hidden: Vec<String> = Vec::new();
    // As typed: the server reads `~/` as its own home directory.
    let mut project_writable = project.sandbox.writable.clone();
    let mut hidden = Vec::new();
    if project.machine.is_some() {
        // The settings of the project's machine name paths there.
        let split = |list: &[String]| -> (Vec<String>, Vec<String>) {
            let (home, rest): (Vec<String>, Vec<String>) = list
                .iter()
                .cloned()
                .partition(|path| path.starts_with("~/"));
            let home = (home.iter())
                .filter_map(|path| home_relative(path, None))
                .collect();
            (home, rest)
        };
        let (home, rest) = split(&settings.writable);
        home_writable.extend(home);
        project_writable.extend(rest);
        (home_hidden, hidden) = split(&settings.hidden);
    } else {
        home_writable.extend(settings.writable.iter().filter_map(relative));
        home_hidden.extend(settings.hidden.iter().filter_map(relative));
    }
    home_writable.extend(rules.writable.iter().filter_map(relative));
    home_hidden.extend(rules.hidden.iter().filter_map(relative));
    // Stand-ins in the home directory go to the server's; other absolute
    // paths stay as they are, which only a Unix path can.
    let files = (rules.files.iter())
        .filter_map(|(inside, content)| {
            let inside = match relative(inside) {
                Some(rest) => format!("~/{rest}"),
                None if inside.starts_with('/') && !cfg!(windows) => inside.clone(),
                None => return None,
            };
            Some((inside, content.clone()))
        })
        .collect();
    let pairs = |list: &[crate::state::GuardEntry]| {
        (list.iter())
            .map(|entry| (entry.guard.clone(), entry.host.clone()))
            .collect()
    };
    Some(SandboxRequest {
        project: project.root.to_string_lossy().into_owned(),
        allowed_hosts: crate::runtime::allowed_hosts(settings, rules),
        any_host: !restricted,
        guards: crate::runtime::proxy_rules(settings, rules).guards,
        blocked: rules.blocked.clone(),
        unblocked: rules.unblocked.clone(),
        blocklists: (rules.blocklists.iter())
            .map(|list| BlocklistSpec {
                id: list.id.clone(),
                urls: list.urls.clone(),
                max_age: list.max_age,
            })
            .collect(),
        logins,
        credential_files,
        login_vars,
        secrets: (rules.secrets.iter())
            .map(|secret| RuleSecret {
                name: secret.fake.clone(),
                fake: secret.fake.clone(),
                value: secret.real.clone(),
                hosts: secret.hosts.clone(),
            })
            .collect(),
        always_allowed: pairs(&project.always_allowed),
        always_blocked: pairs(&project.always_blocked),
        home_writable,
        home_read_only,
        home_hidden,
        hidden,
        project_writable,
        project_readable: project.sandbox.readable.clone(),
        files,
    })
}

/// `path` relative to this machine's home directory `home`, as a server
/// takes it: `~/x` and an absolute path inside `home` both become `x`.
fn home_relative(path: &str, home: Option<&Path>) -> Option<String> {
    let rest = match path.strip_prefix("~/") {
        Some(rest) => rest.to_owned(),
        None => {
            let rest = Path::new(path).strip_prefix(home?).ok()?;
            rest.to_str()?.replace('\\', "/")
        }
    };
    let rest = rest.trim_end_matches('/');
    (!rest.is_empty()).then(|| rest.to_owned())
}

/// A number that changes when `request` does, to tell when to ask the
/// server again.
pub(crate) fn fingerprint(request: &SandboxRequest) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(request)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

/// Puts the server's proxy into `policy`, the sandbox of a remote project
/// as `runtime::sandbox_env` built it, with the variables of `rules`.
pub(crate) fn apply(policy: &mut SandboxPolicy, grant: &SandboxGrant, rules: &SandboxRules) {
    let mut proxy = grant.proxy.clone();
    // Servers up to 0.1.7 do not name their system's CA bundles. None is
    // covered then: this machine's paths may not exist there. Programs that
    // read the CA variables still trust the proxy.
    proxy.system_ca_bundles.get_or_insert_default();
    policy.proxy = Some(proxy);
    policy.bridge = Some(grant.bridge.clone());
    // Its own network namespace, which reaches out through the bridge only.
    policy.host_network = false;
    policy.vars.extend(rules.vars.iter().cloned());
    policy.vars.extend(grant.vars.iter().cloned());
    let path = |p: &String| PathBuf::from(p);
    policy.writable.extend(grant.writable.iter().map(path));
    policy.read_only.extend(grant.read_only.iter().map(path));
    policy.readable.extend(grant.readable.iter().map(path));
    policy
        .hidden_dirs
        .extend(grant.hidden_dirs.iter().map(path));
    policy
        .hidden_files
        .extend(grant.hidden_files.iter().map(path));
    (policy.files)
        .extend((grant.read_only_files.iter()).map(|(host, inside)| (path(host), path(inside))));
    (policy.synced).extend((grant.files.iter()).map(|(host, inside)| (path(host), path(inside))));
    if policy.kind.redirects() {
        (policy.redirects)
            .extend((grant.redirects.iter()).map(|(host, inside)| (path(host), path(inside))));
    }
}

/// Asks the server of `env` for a sandbox. `Ok(None)` when it has no
/// sandbox service.
pub(crate) fn prepare(
    env: &Environment,
    request: &SandboxRequest,
) -> Result<Option<SandboxGrant>, String> {
    cmdterm_remote::sandboxes::client::prepare(env, request)
}

/// The shortest and longest pause before a relay connects again.
const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Answers to one kind of a server's jobs, by server and job id: `None`
/// while one is made, then what was sent back, which goes again when the
/// server still lists the job, as when the answer was lost with the
/// connection.
type Answers<R> = Arc<Mutex<HashMap<(String, u64), Option<R>>>>;

/// The guards servers' jobs ask under, with the user's modes; `None` when
/// one allows.
#[derive(Clone)]
struct Guards {
    sign: Option<GuardRule>,
    agent: Option<GuardRule>,
}

impl Guards {
    fn from(guards: &[GuardRule]) -> Self {
        let find = |id: &str| guards.iter().find(|guard| guard.id == id).cloned();
        Self {
            sign: find(cmdterm_env::GIT_SIGN_GUARD),
            agent: find(cmdterm_env::SSH_AGENT_GUARD),
        }
    }
}

/// The relays of servers' questions, signatures and SSH agent requests,
/// one per server once its sandboxes or terminals that sign here run,
/// until the app quits.
pub(crate) struct Relays {
    running: Arc<Mutex<HashSet<String>>>,
    guards: Arc<RwLock<Guards>>,
    signatures: Answers<SignOutput>,
    agent: Answers<Vec<u8>>,
}

impl Default for Relays {
    fn default() -> Self {
        Self {
            running: Arc::default(),
            guards: Arc::new(RwLock::new(Guards::from(&cmdterm_env::builtin_guards()))),
            signatures: Arc::default(),
            agent: Arc::default(),
        }
    }
}

impl Relays {
    /// Starts the relay of the server at `address` unless it runs. A server
    /// without the relay's channel ends it, and the next call tries again.
    pub(crate) fn ensure(
        &self,
        address: &str,
        env: Environment,
        approvals: Arc<Approvals>,
        links: Arc<crate::open_url::LinkOpener>,
    ) {
        {
            let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            if !running.insert(address.to_owned()) {
                return;
            }
        }
        let relay = Relay {
            address: address.to_owned(),
            env,
            approvals,
            links,
            guards: Arc::clone(&self.guards),
            signatures: Arc::clone(&self.signatures),
            agent: Arc::clone(&self.agent),
        };
        let running = Arc::clone(&self.running);
        std::thread::spawn(move || {
            let mut pause = RETRY_MIN;
            loop {
                let started = Instant::now();
                if !relay.run() {
                    (running.lock().unwrap_or_else(PoisonError::into_inner)).remove(&relay.address);
                    return;
                }
                if started.elapsed() > RETRY_MAX {
                    pause = RETRY_MIN;
                }
                std::thread::sleep(pause);
                pause = (pause * 2).min(RETRY_MAX);
            }
        });
    }

    /// Sets the guards servers' jobs ask under from `guards`, which leave
    /// out the ones that allow.
    pub(crate) fn set_guards(&self, guards: &[GuardRule]) {
        *self.guards.write().unwrap_or_else(PoisonError::into_inner) = Guards::from(guards);
    }
}

/// What a server's question is about, as [`Approvals`] shows it here.
#[derive(PartialEq, Eq)]
struct Asked {
    scope: String,
    guard: String,
    host: String,
    method: String,
    target: String,
}

impl Asked {
    fn is(&self, question: &cmdterm_env::Approval) -> bool {
        question.scope.as_deref() == Some(&self.scope)
            && question.guard == self.guard
            && question.host == self.host
            && question.method == self.method
            && question.target == self.target
    }
}

/// One server's relay.
struct Relay {
    address: String,
    env: Environment,
    approvals: Arc<Approvals>,
    links: Arc<crate::open_url::LinkOpener>,
    guards: Arc<RwLock<Guards>>,
    signatures: Answers<SignOutput>,
    agent: Answers<Vec<u8>>,
}

/// Writes `value` as one JSON line.
fn send_line(stdin: &Mutex<ChildStdin>, value: &impl serde::Serialize) {
    let mut line = serde_json::to_vec(value).unwrap_or_default();
    line.push(b'\n');
    let mut stdin = stdin.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = stdin.write_all(&line).and_then(|()| stdin.flush());
}

/// Answers the jobs a server waits for now, `jobs` by id: each one not
/// seen before with `work` on a thread of its own, and each one answered
/// before whose answer the server did not get with that answer again.
/// `send` sends an answer.
fn answer_jobs<J, R>(
    address: &str,
    answers: &Answers<R>,
    jobs: Vec<(u64, J)>,
    work: impl Fn(J) -> R + Clone + Send + 'static,
    send: impl Fn(u64, &R) + Clone + Send + 'static,
) where
    J: Send + 'static,
    R: Clone + Send + 'static,
{
    let mut known = answers.lock().unwrap_or_else(PoisonError::into_inner);
    // Answers the server no longer waits for are done with.
    known.retain(|(server, id), answer| {
        server != address || answer.is_none() || jobs.iter().any(|(job, _)| job == id)
    });
    for (id, job) in jobs {
        let key = (address.to_owned(), id);
        match known.get(&key) {
            Some(Some(answer)) => send(id, answer),
            Some(None) => {}
            None => {
                known.insert(key.clone(), None);
                let (answers, work, send) = (Arc::clone(answers), work.clone(), send.clone());
                std::thread::spawn(move || {
                    let answer = work(job);
                    send(id, &answer);
                    (answers.lock().unwrap_or_else(PoisonError::into_inner))
                        .insert(key, Some(answer));
                });
            }
        }
    }
}

impl Relay {
    /// Streams the questions, signatures and agent requests of the server
    /// until the connection ends. Each one waits on a thread of its own.
    /// False when the server has no such channel, as an older one.
    fn run(&self) -> bool {
        let Ok(mut child) = (self.env.command(EVENTS).to_std())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return true;
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return true;
        };
        let stdin = Arc::new(Mutex::new(stdin));
        send_line(
            &stdin,
            &Hello {
                hello: Capabilities {
                    sign: true,
                    agent: true,
                },
            },
        );
        // What each question asked here is about, by its id there.
        let mut asked: HashMap<u64, Asked> = HashMap::new();
        let mut heard = false;
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else {
                break;
            };
            heard = true;
            let Ok(event) = serde_json::from_str::<Event>(&line) else {
                continue;
            };
            match event {
                Event::Pending { approvals: pending } => {
                    // One answered on another device, such as the desktop
                    // whose project it is about, needs no answer here.
                    asked.retain(|id, about| {
                        if pending.iter().any(|question| question.id == *id) {
                            return true;
                        }
                        if !pending
                            .iter()
                            .any(|question| self.about(question) == *about)
                        {
                            self.approvals.withdraw(|question| about.is(question));
                        }
                        false
                    });
                    for question in pending {
                        if let std::collections::hash_map::Entry::Vacant(new) =
                            asked.entry(question.id)
                        {
                            new.insert(self.about(&question));
                            self.ask(question, &stdin);
                        }
                    }
                }
                Event::Open { project: _, link } => {
                    let links = Arc::clone(&self.links);
                    std::thread::spawn(move || {
                        let _ = links.open(None, &link);
                    });
                }
                Event::Signing { jobs } => self.sign(jobs, &stdin),
                Event::Agent { requests } => self.answer_agent(requests, &stdin),
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        if heard {
            return true;
        }
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            use std::io::Read;
            let _ = pipe.by_ref().take(64 * 1024).read_to_string(&mut stderr);
        }
        !unknown_program(&stderr)
    }

    /// The approvals' scope of questions about `project` on this server.
    fn scope(&self, project: Option<&str>) -> String {
        format!("remote:{}:{}", self.address, project.unwrap_or_default())
    }

    fn about(&self, question: &WireApproval) -> Asked {
        Asked {
            scope: self.scope(question.project.as_deref()),
            guard: question.guard.clone(),
            host: question.host.clone(),
            method: question.method.clone(),
            target: question.target.clone(),
        }
    }

    fn ask(&self, question: WireApproval, stdin: &Arc<Mutex<ChildStdin>>) {
        let (approvals, stdin) = (Arc::clone(&self.approvals), Arc::clone(stdin));
        let links = Arc::clone(&self.links);
        let scope = self.scope(question.project.as_deref());
        std::thread::spawn(move || {
            let guard = GuardRule {
                id: question.guard.clone(),
                title: question.title.clone(),
                hosts: Vec::new(),
                requests: Vec::new(),
                mode: GuardMode::Ask,
                kind: None::<GuardKind>,
            };
            let allow = approvals.ask_about(
                &guard,
                Some(&scope),
                &question.host,
                &question.method,
                &question.target,
                question.detail.clone(),
                None,
            );
            // A link opens in the browser of whoever allowed it.
            let done = allow
                && question.guard == cmdterm_env::OPEN_URL_GUARD
                && links.open_allowed(&question.target).is_ok();
            let answer = Answer {
                id: question.id,
                allow,
                session: false,
                done,
            };
            send_line(&stdin, &answer);
        });
    }

    /// Makes the signatures the server waits for with this machine's keys.
    fn sign(&self, jobs: Vec<WireSign>, stdin: &Arc<Mutex<ChildStdin>>) {
        let guard = (self.guards.read().unwrap_or_else(PoisonError::into_inner))
            .sign
            .clone();
        let approvals = Arc::clone(&self.approvals);
        let jobs = (jobs.into_iter())
            .map(|wire| (wire.id, (self.scope(wire.project.as_deref()), wire.job)))
            .collect();
        let stdin = Arc::clone(stdin);
        answer_jobs(
            &self.address,
            &self.signatures,
            jobs,
            move |(scope, job): (String, cmdterm_env::SignJob)| {
                cmdterm_env::sign_here(&job, guard.as_ref(), Some(&approvals), Some(&scope))
            },
            move |id, output: &SignOutput| {
                let signed = Signed {
                    signed: id,
                    output: output.clone(),
                };
                send_line(&stdin, &signed);
            },
        );
    }

    /// Answers the SSH agent requests of the server's terminals with this
    /// machine's agent.
    fn answer_agent(&self, requests: Vec<WireAgent>, stdin: &Arc<Mutex<ChildStdin>>) {
        let guard = (self.guards.read().unwrap_or_else(PoisonError::into_inner))
            .agent
            .clone();
        let approvals = Arc::clone(&self.approvals);
        let scope = self.scope(None);
        let jobs = (requests.into_iter())
            .map(|request| (request.id, request.message))
            .collect();
        let stdin = Arc::clone(stdin);
        answer_jobs(
            &self.address,
            &self.agent,
            jobs,
            move |message: Vec<u8>| {
                cmdterm_env::ssh_agent::answer_here(
                    &message,
                    guard.as_ref(),
                    Some(&approvals),
                    Some(&scope),
                )
            },
            move |id, message: &Vec<u8>| {
                let answer = AgentAnswer {
                    agent: id,
                    message: message.clone(),
                };
                send_line(&stdin, &answer);
            },
        );
    }
}

/// Whether `stderr` of a failed open says the server does not know the
/// program, as an older server without the channel says.
fn unknown_program(stderr: &str) -> bool {
    stderr.contains("unknown program")
        || stderr.contains("No such file")
        || stderr.contains("not found")
}

/// What terminals in `env` ask the server for with
/// [`cmdterm_remote::sandboxes::FORWARD_VAR`]: signing and the SSH agent on
/// this machine, as `settings` turn them on. Only terminals on a
/// scriptschnell-term server, on its host or in its VMs, outside sandboxes
/// and containers, ask.
pub(crate) fn forwards(
    env: &Environment,
    settings: &crate::state::RemoteSettings,
) -> Option<String> {
    let Environment::Remote(_) = env else {
        return None;
    };
    Forwards {
        sign: settings.forward_signing,
        agent: settings.forward_ssh_agent,
    }
    .value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_ask_until_the_settings_say_otherwise() {
        let relays = Relays::default();
        let guards = |relays: &Relays| relays.guards.read().unwrap().clone();
        let modes = |guards: Guards| (guards.sign.map(|g| g.mode), guards.agent.map(|g| g.mode));
        let ask = Some(GuardMode::Ask);
        assert_eq!(modes(guards(&relays)), (ask, ask));
        let mut block = guards(&relays).sign.unwrap();
        block.mode = GuardMode::Block;
        relays.set_guards(&[block]);
        // The rules leave out a guard that allows.
        assert_eq!(modes(guards(&relays)), (Some(GuardMode::Block), None));
    }

    #[test]
    fn answers_go_again_until_the_server_has_them() {
        let answers: Answers<u32> = Arc::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let send = move |id: u64, answer: &u32| tx.send((id, *answer)).unwrap();
        let work = |job: u32| job * 2;
        answer_jobs("s", &answers, vec![(1, 5)], work, send.clone());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (1, 10));
        while answers.lock().unwrap().get(&("s".into(), 1)) != Some(&Some(10)) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Listed again, as after a lost connection: the same answer goes
        // again without the work.
        answer_jobs("s", &answers, vec![(1, 99)], work, send.clone());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (1, 10));
        // No longer listed: forgotten.
        answer_jobs("s", &answers, Vec::new(), work, send);
        assert!(answers.lock().unwrap().is_empty());
        assert!(unknown_program(
            "exec: cmdterm-remote:sandbox-events: No such file or directory"
        ));
        assert!(!unknown_program("connection refused"));
    }

    #[test]
    fn terminals_on_a_server_and_in_its_vms_ask_for_forwards() {
        let settings = crate::state::RemoteSettings::default();
        let host = Environment::Remote(cmdterm_env::RemoteTarget::new("server"));
        assert_eq!(forwards(&host, &settings).as_deref(), Some("sign"));
        let mut vm = cmdterm_env::RemoteTarget::new("server");
        vm.vm = Some("ci".into());
        assert_eq!(
            forwards(&Environment::Remote(vm), &settings).as_deref(),
            Some("sign")
        );
        let local_vm = Environment::Vm(cmdterm_env::VmTarget { name: "ci".into() });
        assert_eq!(forwards(&local_vm, &settings), None);
        assert_eq!(forwards(&Environment::Local, &settings), None);
        let both = crate::state::RemoteSettings {
            forward_ssh_agent: true,
            ..settings
        };
        assert_eq!(forwards(&host, &both).as_deref(), Some("sign,agent"));
    }

    #[test]
    fn the_request_carries_the_agents_logins_and_the_extensions_secrets() {
        let settings = SandboxSettings {
            network: true,
            restrict_network: true,
            ..SandboxSettings::default()
        };
        let rules = SandboxRules {
            hosts: vec!["registry.npmjs.org".into()],
            secrets: vec![cmdterm_env::SecretRule {
                fake: "npm_fake".into(),
                real: "npm_real".into(),
                hosts: vec!["registry.npmjs.org".into()],
            }],
            vars: vec![("NPM_TOKEN".into(), "npm_fake".into())],
            writable: vec!["~/.npm".into(), "/opt/elsewhere".into()],
            hidden: vec!["~/.config/tea/credentials.json".into()],
            files: vec![
                ("~/.npmrc".into(), "token=npm_fake\n".into()),
                ("C:relative".into(), String::new()),
            ],
            ..SandboxRules::default()
        };
        let mut state = crate::state::AppState::default();
        let env = Environment::Remote(cmdterm_env::RemoteTarget::new("server"));
        let id = state.add_project(
            "app".into(),
            env,
            "/srv/app".into(),
            crate::vcs::VcsKind::Git,
            None,
        );
        let mut project = state.project(id).unwrap().clone();
        project.sandbox.writable = vec!["~/shared".into(), "/srv/data".into()];
        project.sandbox.readable = vec!["~/.ssh/known_hosts".into()];
        let request = request(&settings, &rules, &project).unwrap();
        // The project's folders go as typed, for the server to resolve.
        assert_eq!(request.project_writable, ["~/shared", "/srv/data"]);
        assert_eq!(request.project_readable, ["~/.ssh/known_hosts"]);
        assert_eq!(request.project, "/srv/app");
        assert!(!request.any_host);
        assert!(
            request
                .allowed_hosts
                .contains(&"registry.npmjs.org".to_owned())
        );
        let claude = request.logins.iter().find(|l| l.id == "claude").unwrap();
        assert!(claude.is_valid());
        assert!(
            request
                .credential_files
                .iter()
                .any(|f| f.path == ".claude/.credentials.json")
        );
        assert!(
            request
                .login_vars
                .iter()
                .any(|v| v.var == "ANTHROPIC_API_KEY"
                    && v.hosts.contains(&"api.anthropic.com".to_owned()))
        );
        assert_eq!(request.secrets[0].value, "npm_real");
        assert!(request.home_writable.contains(&".claude".to_owned()));
        // Home paths of the settings and the extensions go relative to the
        // server's home; other paths of this machine stay here.
        assert!(request.home_writable.contains(&".npm".to_owned()));
        assert!(request.home_writable.contains(&".cache".to_owned()));
        assert!(
            !request
                .home_writable
                .iter()
                .any(|p| p.contains("elsewhere"))
        );
        assert!(request.home_hidden.contains(&".ssh".to_owned()));
        assert!((request.home_hidden).contains(&".config/tea/credentials.json".to_owned()));
        assert_eq!(
            request.files,
            [("~/.npmrc".to_owned(), "token=npm_fake\n".to_owned())]
        );
        assert_eq!(
            home_relative("/home/u/.cargo/registry", Some(Path::new("/home/u"))).as_deref(),
            Some(".cargo/registry")
        );
        assert_eq!(home_relative("/home/u", Some(Path::new("/home/u"))), None);
        assert_eq!(
            home_relative("/home/uv/x", Some(Path::new("/home/u"))),
            None
        );
        let off = SandboxSettings {
            network: false,
            ..SandboxSettings::default()
        };
        assert!(
            super::request(&off, &rules, &project).is_none(),
            "no network, no proxy"
        );

        let grant = SandboxGrant {
            proxy: cmdterm_env::SandboxProxy {
                socket: "/run/x/proxy.sock".into(),
                port: 1,
                ca_bundle: None,
                system_ca_bundles: None,
                token: None,
            },
            bridge: vec!["/usr/bin/scriptschnell-term-proxy-bridge".into()],
            vars: vec![("API_KEY".into(), "fake".into())],
            files: vec![(
                "/data/c.json".into(),
                "/home/u/.claude/.credentials.json".into(),
            )],
            read_only_files: Vec::new(),
            writable: vec!["/home/u/.claude".into()],
            read_only: vec!["/home/u/.ssh/known_hosts".into()],
            readable: vec!["/home/u/.ssh/known_hosts".into()],
            project_folders: true,
            hidden_dirs: vec!["/home/u/.config/scriptschnell-term/remote".into()],
            hidden_files: vec!["/home/u/.netrc".into()],
            redirects: vec![("/data/state".into(), "/home/u/.local/state".into())],
            scope: "k:1".into(),
        };
        let mut policy = SandboxPolicy::local(Vec::new(), &[], true);
        policy.host_network = true;
        apply(&mut policy, &grant, &rules);
        assert!(!policy.host_network);
        assert_eq!(
            policy.proxy.as_ref().unwrap().system_ca_bundles,
            Some(Vec::new()),
            "an older server's sandbox must not cover this machine's CA bundles"
        );
        assert_eq!(policy.bridge.as_deref(), Some(&grant.bridge[..]));
        assert!(
            policy
                .vars
                .contains(&("NPM_TOKEN".into(), "npm_fake".into()))
        );
        assert!(policy.vars.contains(&("API_KEY".into(), "fake".into())));
        assert_eq!(policy.synced.len(), 1);
        let state = ("/data/state".into(), "/home/u/.local/state".into());
        let expected = if policy.kind.redirects() {
            vec![state]
        } else {
            Vec::new()
        };
        assert_eq!(policy.redirects, expected);
        assert_eq!(policy.hidden_dirs.len(), 1);
        assert_eq!(policy.hidden_files, [PathBuf::from("/home/u/.netrc")]);
        let known_hosts = PathBuf::from("/home/u/.ssh/known_hosts");
        assert_eq!(policy.readable, std::slice::from_ref(&known_hosts));
        assert_eq!(policy.read_only, [known_hosts]);
    }
}
