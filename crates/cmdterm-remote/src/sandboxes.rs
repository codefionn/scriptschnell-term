//! Sandboxes of clients on this server, with the server's own proxy.
//!
//! A client that starts a sandboxed terminal here first opens a channel
//! whose program is [`PROGRAM`], with a [`SandboxRequest`] as its input: the
//! project, the hosts its settings allow, its guards and blocklists, the
//! logins of the coding agents it knows, and the secrets its extensions
//! give sandboxes, with their real values. The server answers with a
//! [`SandboxGrant`]: the endpoint of a proxy that runs in this process, the
//! bridge that reaches it from inside bubblewrap, and the variables that
//! hand the sandbox fakes of the project's secrets. The terminal's
//! sandbox then has no network of its own, only that proxy, and never
//! holds a real secret:
//!
//! - Project secrets are set from the client and kept in the vault
//!   (`vault.rs`); sandboxes get them as fakes.
//! - Extensions' secrets come with each request and are kept in the vault
//!   too, so they stay with the server.
//! - Coding agents' logins pass the proxy's token endpoints
//!   (`cmdterm_env::LoginRule`): the proxy keeps the tokens in the vault and
//!   gives the sandbox fakes. Credentials an agent left in its files before
//!   (`CredentialFile`), and API keys in the server's own environment
//!   (`LoginVar`), are taken into the vault the same way the first time a
//!   sandbox starts.
//!
//! A key's logins are shared by its projects, as the agents' files are.
//!
//! Guarded requests, such as a push, wait for the client: a channel whose
//! program is [`EVENTS`] streams the questions of the key's sandboxes as
//! JSON lines ([`Event`]) and takes the answers back ([`Answer`]). Links
//! that programs in a sandbox open go to the client the same way. Without a
//! client the questions wait, then refuse, as on the client's own machine.
//!
//! Commits and tags are signed on the client, with the user's keys: the
//! proxy hands each signature to the key's [`Hub`] as a
//! [`cmdterm_env::SignJob`], which goes to every client that said it signs
//! ([`Hello`]) in an [`Event::Signing`] line, and the first [`Signed`]
//! answer goes back to git. The client asks its user under its own guard.
//! A job waits for a client for `sign_wait_secs` (`server.json`, ten
//! minutes by default), also while none is connected, so a commit made
//! while the user's machine is offline is signed once it connects again.
//! A key whose only connected clients do not sign, as older ones, signs
//! on this server as before.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use cmdterm_env::{
    Approvals, Blocking, Blocklist, GuardRule, LoginRule, LoginToken, NetworkProxy, ProxyRules,
    SandboxProxy, SecretRule, SignJob, SignOutput, login_fake, login_fake_name, named_fake_secret,
    remember_named_fake,
};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

use crate::exec::{Channel, Outbox};
use crate::proto::Msg;
use crate::vault::{Entry, Kind, Vault};

mod forward;

pub use forward::{FORWARD_VAR, Forwards, GUEST_FORWARD_VAR};
#[cfg(unix)]
pub(crate) use forward::{add_git_config, bridge_program};

/// The program of the channel that prepares a sandbox.
pub const PROGRAM: &str = "cmdterm-remote:sandbox";
/// The program of the channel that streams a key's questions and links.
pub const EVENTS: &str = "cmdterm-remote:sandbox-events";

/// How long a signature waits for a client unless `server.json` says
/// otherwise.
pub const DEFAULT_SIGN_WAIT: Duration = Duration::from_secs(10 * 60);

const MAX_REQUEST: usize = 4 * 1024 * 1024;
/// The longest line a client sends on [`EVENTS`]: an answer, or a
/// signature with what gpg printed.
const MAX_CLIENT_LINE: usize = 1024 * 1024;
const MAX_CREDENTIAL_FILE: u64 = 1024 * 1024;
const MAX_BLOCKLIST: u64 = 64 * 1024 * 1024;

/// What a client asks for, as JSON on [`PROGRAM`]'s input.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SandboxRequest {
    /// The project's root on this server.
    pub project: String,
    /// Hosts the sandbox may reach, as in the client's settings.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Every host is allowed; the proxy applies its rules only.
    #[serde(default)]
    pub any_host: bool,
    /// Guards with the user's modes.
    #[serde(default)]
    pub guards: Vec<GuardRule>,
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub unblocked: Vec<String>,
    #[serde(default)]
    pub blocklists: Vec<BlocklistSpec>,
    #[serde(default)]
    pub logins: Vec<LoginRule>,
    #[serde(default)]
    pub credential_files: Vec<CredentialFile>,
    #[serde(default)]
    pub login_vars: Vec<LoginVar>,
    /// Secrets of the client's extensions, real values and all.
    #[serde(default)]
    pub secrets: Vec<RuleSecret>,
    /// `(guard, host)` pairs the project allows or blocks for good.
    #[serde(default)]
    pub always_allowed: Vec<(String, String)>,
    #[serde(default)]
    pub always_blocked: Vec<(String, String)>,
    /// Paths in this server's home directory that sandboxes may write,
    /// such as agents' state directories, relative to it.
    #[serde(default)]
    pub home_writable: Vec<String>,
    /// Paths inside those that stay read-only, such as agents' settings
    /// and hooks, which run outside the sandbox too.
    #[serde(default)]
    pub home_read_only: Vec<String>,
    /// Paths relative to the home directory that the sandbox must not
    /// see, such as `.ssh`: the client's hidden paths and its extensions'.
    #[serde(default)]
    pub home_hidden: Vec<String>,
    /// Absolute paths on this server that the sandbox must not see, which
    /// its app's own settings hide.
    #[serde(default)]
    pub hidden: Vec<String>,
    /// The project's own folders that sandboxes may write, as its Project
    /// page lists them: absolute paths on this server, or paths that start
    /// with `~/` in its home directory. One that is missing here, holds a
    /// hidden path, or lies in or holds this server's own directories is
    /// left out.
    #[serde(default)]
    pub project_writable: Vec<String>,
    /// The same for the project's folders that sandboxes may read. They
    /// show through hidden paths and stay read-only inside writable ones.
    #[serde(default)]
    pub project_readable: Vec<String>,
    /// Files that stand in for sandbox files, as (sandbox path, content):
    /// extensions' configuration files with fakes. A path that starts with
    /// `~/` is in this server's home directory.
    #[serde(default)]
    pub files: Vec<(String, String)>,
}

/// A list of blocked hosts the server downloads itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlocklistSpec {
    pub id: String,
    pub urls: Vec<String>,
    pub max_age: u64,
}

/// A file in the home directory where an agent keeps its login, with the
/// JSON fields that hold tokens, as dotted paths (`claudeAiOauth.accessToken`)
/// and the field of the login's answers each one is (`access_token`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialFile {
    pub path: String,
    pub login: String,
    pub fields: Vec<(String, String)>,
}

/// A variable an agent logs in with, and the hosts its value goes to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginVar {
    pub var: String,
    pub hosts: Vec<String>,
}

/// One secret of an extension: the fake the client's sandboxes hold and
/// the real value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSecret {
    /// `<extension>:<n>` where the extension named it, else its fake.
    pub name: String,
    pub fake: String,
    pub value: String,
    pub hosts: Vec<String>,
}

impl std::fmt::Debug for RuleSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleSecret")
            .field("name", &self.name)
            .field("fake", &self.fake)
            .field("hosts", &self.hosts)
            .finish_non_exhaustive()
    }
}

/// What the server answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxGrant {
    /// The proxy's endpoint on this server, without a token: the bridge
    /// reaches it through its socket.
    pub proxy: SandboxProxy,
    /// The bridge's command line on this server.
    pub bridge: Vec<String>,
    /// Variables with fakes: project secrets and agents' API keys.
    pub vars: Vec<(String, String)>,
    /// Agents' credential files with fakes, as (copy on this server, path
    /// in the sandbox), for [`cmdterm_env::SandboxPolicy::synced`].
    #[serde(default)]
    pub files: Vec<(String, String)>,
    /// The request's stand-in files, as (file on this server, path in the
    /// sandbox), for [`cmdterm_env::SandboxPolicy::files`].
    #[serde(default)]
    pub read_only_files: Vec<(String, String)>,
    /// The request's home paths that exist here, made absolute.
    #[serde(default)]
    pub writable: Vec<String>,
    #[serde(default)]
    pub read_only: Vec<String>,
    /// Paths that show through the hidden ones: the project's readable
    /// folders, which `read_only` lists too.
    #[serde(default)]
    pub readable: Vec<String>,
    /// Whether this server took the request's project folders. Then the
    /// lists above hold the ones that apply, and the client binds none of
    /// its own. Servers from before leave it false.
    #[serde(default)]
    pub project_folders: bool,
    /// Directories the sandbox must not see: this server's keys, its vault
    /// and the copies of agents' credentials.
    #[serde(default)]
    pub hidden_dirs: Vec<String>,
    /// Files the sandbox must not see, from the request's hidden paths.
    #[serde(default)]
    pub hidden_files: Vec<String>,
    /// Directories of the project's own on this server that the sandbox
    /// sees, and may write, in place of the server's, as (directory here,
    /// path in the sandbox), for [`cmdterm_env::SandboxPolicy::redirects`]:
    /// the state directory.
    #[serde(default)]
    pub redirects: Vec<(String, String)>,
    /// The scope of the proxy's questions.
    pub scope: String,
}

/// A question about a guarded request, as [`EVENTS`] sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireApproval {
    pub id: u64,
    pub guard: String,
    pub title: String,
    /// The project's root.
    pub project: Option<String>,
    pub host: String,
    pub method: String,
    pub target: String,
    pub detail: Option<String>,
}

/// One line of [`EVENTS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum Event {
    /// Every question waiting now, after each change.
    Pending { approvals: Vec<WireApproval> },
    /// A program in a sandbox of `project` asks to open `link`.
    Open {
        project: Option<String>,
        link: String,
    },
    /// Every signature waiting now, after each change. Only clients that
    /// said they sign ([`Hello`]) get it.
    Signing { jobs: Vec<WireSign> },
    /// Every SSH agent request of terminals on this server's host waiting
    /// now, after each change (see `forward.rs`). Only clients that said
    /// they answer them ([`Hello`]) get it.
    Agent { requests: Vec<WireAgent> },
}

/// An SSH agent request, as [`EVENTS`] sends it: the message without its
/// length, in base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireAgent {
    pub id: u64,
    #[serde(with = "base64_bytes")]
    pub message: Vec<u8>,
}

/// The line a client sends on [`EVENTS`] with the answer of its SSH agent
/// to a [`WireAgent`] request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAnswer {
    pub agent: u64,
    #[serde(with = "base64_bytes")]
    pub message: Vec<u8>,
}

/// Bytes as standard base64 in JSON.
mod base64_bytes {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

/// A signature a sandbox waits for, as [`EVENTS`] sends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSign {
    pub id: u64,
    /// The project's root.
    pub project: Option<String>,
    pub job: SignJob,
}

/// The line a client sends first on [`EVENTS`] to say what it takes
/// besides questions and links. Servers from before it skip the line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub hello: Capabilities,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// The client signs [`Event::Signing`] jobs.
    #[serde(default)]
    pub sign: bool,
    /// The client answers [`Event::Agent`] requests.
    #[serde(default)]
    pub agent: bool,
}

/// The line a client sends on [`EVENTS`] for a signature it made or
/// refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    pub signed: u64,
    #[serde(flatten)]
    pub output: SignOutput,
}

/// One line a client sends on [`EVENTS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub id: u64,
    pub allow: bool,
    /// Allow it and its kind for as long as the server runs.
    #[serde(default)]
    pub session: bool,
    /// The client did what the question was about, such as opening the link
    /// in its own browser.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

/// Set in the ids of the serving app's own questions ([`AppQuestions`]),
/// which count apart from those of the server's proxies.
const APP_QUESTION: u64 = 1 << 63;

/// The questions of one project of the serving app whose sandboxes run
/// commands for a key. They show in the app and on the key's clients, and
/// the first answer counts.
struct AppQuestions {
    approvals: Arc<Approvals>,
    scope: String,
    /// The project's root.
    project: String,
}

impl AppQuestions {
    fn pending(&self) -> impl Iterator<Item = cmdterm_env::Approval> + use<> {
        let scope = self.scope.clone();
        (self.approvals.pending().into_iter())
            .filter(move |question| question.scope.as_deref() == Some(&scope))
    }
}

/// The questions, links and signatures of one key's sandboxes, and who
/// hears them.
struct Hub {
    approvals: Arc<Approvals>,
    app: Mutex<Vec<AppQuestions>>,
    /// Held while the questions are listed and sent, so no listener gets an
    /// older list after a newer one.
    order: Mutex<()>,
    listeners: Mutex<Vec<(u64, SyncSender<String>)>>,
    next: AtomicU64,
    /// Project roots by scope, for the questions.
    projects: Mutex<HashMap<String, String>>,
    /// The listeners that sign.
    signers: Mutex<HashSet<u64>>,
    /// Signatures waiting for a client.
    signing: Queue<SignJob, SignOutput>,
    /// The listeners that answer the SSH agent requests of terminals on
    /// this server's host (`forward.rs`).
    agents: Mutex<HashSet<u64>>,
    /// Those requests while they wait for a client.
    agent: Queue<Vec<u8>, Vec<u8>>,
    /// The client's last list of keys, which the agent answers while no
    /// client is connected. Windows servers have no agent socket.
    #[cfg_attr(not(unix), allow(dead_code))]
    identities: Mutex<Option<Vec<u8>>>,
}

impl Hub {
    fn new() -> Arc<Self> {
        Arc::new_cyclic(|weak: &Weak<Hub>| {
            let weak = weak.clone();
            Hub {
                approvals: Arc::new(Approvals::new(move || {
                    if let Some(hub) = weak.upgrade() {
                        hub.send_pending();
                    }
                })),
                app: Mutex::default(),
                order: Mutex::default(),
                listeners: Mutex::default(),
                next: AtomicU64::new(1),
                projects: Mutex::default(),
                signers: Mutex::default(),
                signing: Queue::default(),
                agents: Mutex::default(),
                agent: Queue::default(),
                identities: Mutex::default(),
            }
        })
    }

    fn project(&self, scope: Option<&str>) -> Option<String> {
        let projects = self.projects.lock().ok()?;
        projects.get(scope?).cloned()
    }

    fn pending_line(&self) -> String {
        let wire = |a: cmdterm_env::Approval, project| WireApproval {
            id: a.id,
            guard: a.guard,
            title: a.title,
            project,
            host: a.host,
            method: a.method,
            target: a.target,
            detail: a.detail,
        };
        let mut approvals: Vec<WireApproval> = (self.approvals.pending().into_iter())
            .map(|a| {
                let project = self.project(a.scope.as_deref());
                wire(a, project)
            })
            .collect();
        for app in self.app.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            approvals.extend(app.pending().map(|a| WireApproval {
                id: a.id | APP_QUESTION,
                ..wire(a, Some(app.project.clone()))
            }));
        }
        line(&Event::Pending { approvals })
    }

    /// Takes a client's answer to a question.
    fn answer(&self, answer: &Answer) {
        let (approvals, id) = if answer.id & APP_QUESTION == 0 {
            (Arc::clone(&self.approvals), answer.id)
        } else {
            let id = answer.id & !APP_QUESTION;
            let app = self.app.lock().unwrap_or_else(|e| e.into_inner());
            // Only the questions this key was asked.
            let Some(asked) = (app.iter()).find(|app| app.pending().any(|a| a.id == id)) else {
                return;
            };
            (Arc::clone(&asked.approvals), id)
        };
        if answer.allow && answer.done {
            approvals.allow_done(id);
        } else if answer.allow && answer.session {
            approvals.allow_for_session(id);
        } else {
            approvals.answer(id, answer.allow);
        }
    }

    fn send_pending(&self) {
        let _order = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let line = self.pending_line();
        self.send(&line);
    }

    /// Sends `line` to every listener; true when one took it.
    fn send(&self, line: &str) -> bool {
        self.send_to(line, None)
    }

    /// Sends `line` to the listeners in `only`, or to every one; true when
    /// one took it.
    fn send_to(&self, line: &str, only: Option<&HashSet<u64>>) -> bool {
        let Ok(mut listeners) = self.listeners.lock() else {
            return false;
        };
        let mut sent = false;
        listeners.retain(|(key, tx)| {
            if only.is_some_and(|only| !only.contains(key)) {
                return true;
            }
            match tx.try_send(line.to_owned()) {
                Ok(()) => {
                    sent = true;
                    true
                }
                Err(mpsc::TrySendError::Full(_)) => true,
                Err(mpsc::TrySendError::Disconnected(_)) => false,
            }
        });
        sent
    }

    fn open_link(&self, scope: Option<&str>, link: &str) -> Result<String, String> {
        let event = Event::Open {
            project: self.project(scope),
            link: link.to_owned(),
        };
        if self.send(&line(&event)) {
            Ok("the link opens on the client's machine once its user allows it".into())
        } else {
            Err("no client is connected to open the link".into())
        }
    }

    /// Sends the signatures that wait to the listeners that sign.
    fn send_signing(&self) {
        let jobs = (self.signing.list().into_iter())
            .map(|(id, project, job)| WireSign { id, project, job })
            .collect();
        let signers = self.signers.lock().map(|s| s.clone()).unwrap_or_default();
        if !signers.is_empty() {
            self.send_to(&line(&Event::Signing { jobs }), Some(&signers));
        }
    }

    /// Sends the agent requests that wait to the listeners that answer them.
    fn send_agent(&self) {
        let requests = (self.agent.list().into_iter())
            .map(|(id, _, message)| WireAgent { id, message })
            .collect();
        let agents = self.agents.lock().map(|s| s.clone()).unwrap_or_default();
        if !agents.is_empty() {
            self.send_to(&line(&Event::Agent { requests }), Some(&agents));
        }
    }

    /// The keys of the listeners connected now.
    fn listener_keys(&self) -> Vec<u64> {
        (self.listeners.lock().ok())
            .map(|listeners| listeners.iter().map(|(key, _)| *key).collect())
            .unwrap_or_default()
    }

    /// Whether listeners are connected and none of them signs, as with
    /// clients from before signing.
    fn only_old_clients(&self) -> bool {
        let keys = self.listener_keys();
        let signers = self.signers.lock().map(|s| s.clone()).unwrap_or_default();
        !keys.is_empty() && !keys.iter().any(|key| signers.contains(key))
    }

    /// Whether a listener that answers agent requests is connected.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn agent_connected(&self) -> bool {
        let agents = self.agents.lock().map(|s| s.clone()).unwrap_or_default();
        self.listener_keys().iter().any(|key| agents.contains(key))
    }

    /// Hands `job` to the clients that sign and waits up to `wait` for the
    /// first one's answer, also while none is connected. `None` when only
    /// clients that do not sign are connected: this server signs then, as
    /// it did before.
    fn sign(&self, job: &SignJob, scope: Option<&str>, wait: Duration) -> Option<SignOutput> {
        if self.only_old_clients() {
            return None;
        }
        let id = self.signing.add(job.clone(), self.project(scope))?;
        self.send_signing();
        let output = self.signing.wait(id, Instant::now() + wait);
        self.send_signing();
        Some(output.unwrap_or_else(|| {
            job.refusal(&format!(
                "cmdterm sandbox: signing: no scriptschnell-term app of yours signed within \
                 {}. The app on your machine signs once it is connected to this server; run \
                 the command again then.\n",
                waited(wait)
            ))
        }))
    }

    /// Takes a client's answer for the signature `id`. The first answer
    /// counts.
    fn finish(&self, id: u64, output: SignOutput) {
        self.signing.finish(id, output);
    }

    /// Hands the agent request `message` to the clients that answer them
    /// and waits up to `wait` for the first answer.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn agent(&self, message: &[u8], wait: Duration) -> Option<Vec<u8>> {
        let id = self.agent.add(message.to_vec(), None)?;
        self.send_agent();
        let answer = self.agent.wait(id, Instant::now() + wait);
        self.send_agent();
        answer
    }
}

/// `wait` for a message: seconds below a minute, else minutes.
fn waited(wait: Duration) -> String {
    let secs = wait.as_secs();
    if secs >= 60 {
        format!("{} min", secs.div_ceil(60))
    } else {
        format!("{secs} s")
    }
}

/// Jobs that wait for a client's answer, by a random id.
struct Queue<J, R> {
    items: Mutex<HashMap<u64, Waiting<J, R>>>,
    done: Condvar,
}

struct Waiting<J, R> {
    job: J,
    project: Option<String>,
    answer: Option<R>,
}

impl<J, R> Default for Queue<J, R> {
    fn default() -> Self {
        Self {
            items: Mutex::default(),
            done: Condvar::new(),
        }
    }
}

impl<J: Clone, R> Queue<J, R> {
    /// Adds `job` and returns its id.
    fn add(&self, job: J, project: Option<String>) -> Option<u64> {
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).ok()?;
        let id = u64::from_be_bytes(id);
        let waiting = Waiting {
            job,
            project,
            answer: None,
        };
        (self.items.lock().unwrap_or_else(|e| e.into_inner())).insert(id, waiting);
        Some(id)
    }

    /// Waits until `deadline` for the answer to `id`, then forgets the job.
    fn wait(&self, id: u64, deadline: Instant) -> Option<R> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let answer = loop {
            if let Some(answer) = items.get_mut(&id).and_then(|w| w.answer.take()) {
                break Some(answer);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break None;
            }
            items = (self.done.wait_timeout(items, left))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        };
        items.remove(&id);
        answer
    }

    /// Takes the answer to `id`. The first one counts.
    fn finish(&self, id: u64, answer: R) {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waiting) = items.get_mut(&id)
            && waiting.answer.is_none()
        {
            waiting.answer = Some(answer);
            self.done.notify_all();
        }
    }

    /// The jobs that wait for an answer, by id.
    fn list(&self) -> Vec<(u64, Option<String>, J)> {
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let mut jobs: Vec<_> = (items.iter())
            .filter(|(_, w)| w.answer.is_none())
            .map(|(id, w)| (*id, w.project.clone(), w.job.clone()))
            .collect();
        jobs.sort_by_key(|(id, _, _)| *id);
        jobs
    }
}

fn line(event: &Event) -> String {
    let mut text = serde_json::to_string(event).unwrap_or_default();
    text.push('\n');
    text
}

/// One project's proxy.
struct ProjectProxy {
    proxy: NetworkProxy,
    endpoint: SandboxProxy,
    ca_bundle: PathBuf,
    /// The last request, applied again when the project's secrets change.
    request: Mutex<Option<SandboxRequest>>,
}

/// The sandboxes of every client on this server.
pub struct Sandboxes {
    vault: Option<Arc<Vault>>,
    /// Why the vault did not open.
    vault_error: Option<String>,
    /// Sockets and CA bundles, gone with the process.
    dir: PathBuf,
    /// Copies of agents' credential files, kept across restarts.
    data: PathBuf,
    /// What sandboxes must not see, besides `dir` and `data`.
    hidden: Vec<PathBuf>,
    /// This server's home directory, where agents keep their files.
    home: Option<PathBuf>,
    /// This server's `XDG_RUNTIME_DIR`, with the sockets of its session.
    runtime: Option<PathBuf>,
    /// This server's `XDG_STATE_HOME` or its default.
    state: Option<PathBuf>,
    /// The bridge's command line, when not this process's own.
    bridge: Option<Vec<String>>,
    projects: Arc<Mutex<HashMap<String, Arc<ProjectProxy>>>>,
    hubs: Mutex<HashMap<String, Arc<Hub>>>,
    lists: Mutex<HashMap<String, Arc<Blocklist>>>,
    /// How long a signature waits for a client, in seconds.
    sign_wait: AtomicU64,
    /// Signing and SSH agents of terminals on this server's host, by key.
    forwards: Mutex<HashMap<String, forward::HostForward>>,
}

impl Sandboxes {
    /// `dir` holds the proxies' sockets and CA bundles, `data` the copies of
    /// agents' credential files, both readable by this user alone.
    /// `hidden` lists more directories sandboxes must not see, such as
    /// the server's keys.
    pub fn new(
        vault: Result<Vault, String>,
        dir: PathBuf,
        data: PathBuf,
        hidden: Vec<PathBuf>,
    ) -> Arc<Self> {
        let (vault, vault_error) = match vault {
            Ok(vault) => (Some(Arc::new(vault)), None),
            Err(error) => (None, Some(error)),
        };
        let absolute = |name: &str| {
            (std::env::var_os(name).map(PathBuf::from)).filter(|path| path.is_absolute())
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let state = absolute("XDG_STATE_HOME")
            .or_else(|| home.as_ref().map(|home| home.join(".local/state")));
        Arc::new(Self {
            vault,
            vault_error,
            dir,
            data,
            hidden,
            home,
            runtime: absolute("XDG_RUNTIME_DIR"),
            state,
            bridge: None,
            projects: Arc::default(),
            hubs: Mutex::default(),
            lists: Mutex::default(),
            sign_wait: AtomicU64::new(DEFAULT_SIGN_WAIT.as_secs()),
            forwards: Mutex::default(),
        })
    }

    /// Sets how long a signature waits for a client, for proxies started
    /// from now on.
    pub fn set_sign_wait(&self, wait: Duration) {
        self.sign_wait.store(wait.as_secs(), Ordering::Relaxed);
    }

    pub fn vault(&self) -> Result<Arc<Vault>, String> {
        self.vault.clone().ok_or_else(|| {
            format!(
                "this server keeps no vault: {}",
                self.vault_error.as_deref().unwrap_or("unknown")
            )
        })
    }

    fn hub(&self, owner: &str) -> Arc<Hub> {
        let mut hubs = self.hubs.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(hubs.entry(owner.to_owned()).or_insert_with(Hub::new))
    }

    /// Answers a [`PROGRAM`] open for `owner`.
    pub fn open(self: &Arc<Self>, id: u32, owner: String, out: Outbox) -> Box<dyn Channel> {
        Box::new(PrepareChannel {
            id,
            owner,
            sandboxes: Arc::clone(self),
            input: Vec::new(),
            out: Some(out),
        })
    }

    /// Also asks `owner`'s clients the questions `approvals` of the serving
    /// app has in `scope`, about `project`, from now on.
    pub(crate) fn share_questions(
        &self,
        owner: &str,
        approvals: &Arc<Approvals>,
        scope: String,
        project: String,
    ) {
        let hub = self.hub(owner);
        let watch = {
            let mut app = hub.app.lock().unwrap_or_else(|e| e.into_inner());
            let same = |known: &AppQuestions| Arc::ptr_eq(&known.approvals, approvals);
            if app.iter().any(|known| same(known) && known.scope == scope) {
                return;
            }
            let watch = !app.iter().any(same);
            app.push(AppQuestions {
                approvals: Arc::clone(approvals),
                scope,
                project,
            });
            watch
        };
        if watch {
            let hub = Arc::downgrade(&hub);
            approvals.watch(move || match hub.upgrade() {
                Some(hub) => {
                    hub.send_pending();
                    true
                }
                None => false,
            });
        }
        hub.send_pending();
    }

    /// Answers an [`EVENTS`] open for `owner`.
    pub fn events(&self, id: u32, owner: &str, out: Outbox) -> Box<dyn Channel> {
        let hub = self.hub(owner);
        let (tx, rx) = mpsc::sync_channel::<String>(64);
        let key = hub.next.fetch_add(1, Ordering::Relaxed);
        {
            let _order = hub.order.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tx.try_send(hub.pending_line());
            if let Ok(mut listeners) = hub.listeners.lock() {
                listeners.push((key, tx));
            }
        }
        std::thread::spawn(move || {
            for line in rx {
                if out.send(Msg::Data(id, line.into_bytes())).is_err() {
                    return;
                }
            }
            let _ = out.send(Msg::Exit(id, 0));
        });
        Box::new(EventsChannel {
            hub,
            key,
            input: Vec::new(),
        })
    }

    /// Starts or updates the proxy of `request.project` for `owner`.
    pub fn prepare(&self, owner: &str, request: &SandboxRequest) -> Result<SandboxGrant, String> {
        let vault = self.vault()?;
        let project = request.project.as_str();
        if !project.starts_with('/') || project.contains('\0') || project.len() > 4096 {
            return Err("the project must be an absolute path".into());
        }
        let bridge = (self.bridge.clone())
            .or_else(cmdterm_env::proxy_bridge_command)
            .ok_or("this server has no proxy bridge (scriptschnell-term-proxy-bridge)")?;
        let hash = project_hash(project);
        let scope = format!("{owner}:{hash}");
        let hub = self.hub(owner);
        if let Ok(mut projects) = hub.projects.lock() {
            projects.insert(scope.clone(), project.to_owned());
        }
        let proxy = self.proxy(owner, &scope, &hash, &hub, &vault)?;

        let logins: Vec<LoginRule> = (request.logins.iter())
            .filter(|login| login.is_valid())
            .cloned()
            .collect();
        let mut secrets = Vec::new();
        let mut vars = Vec::new();
        let mut hosts: Vec<String> = request.allowed_hosts.clone();

        // The project's own secrets.
        for (_, name, mut entry) in vault.list(owner, Kind::Secret, Some(project))? {
            let fake_name = format!("secret:{scope}:{name}");
            let fake = match &entry.fake {
                Some(fake) => remember_named_fake(&fake_name, fake),
                None => {
                    let fake = named_fake_secret(&fake_name, &entry.value);
                    entry.fake = Some(fake.clone());
                    vault.put(owner, Kind::Secret, project, &name, &entry)?;
                    fake
                }
            };
            if let Some(var) = &entry.var {
                vars.push((var.clone(), fake.clone()));
            }
            hosts.extend(entry.hosts.iter().cloned());
            secrets.push(SecretRule {
                fake,
                real: entry.value.clone(),
                hosts: entry.hosts.clone(),
            });
        }

        // Extensions' secrets, kept for the next start.
        for secret in &request.secrets {
            if secret.fake.is_empty()
                || secret.value.is_empty()
                || secret.hosts.iter().any(|h| h == "*")
            {
                continue;
            }
            let entry = Entry {
                value: secret.value.clone(),
                hosts: secret.hosts.clone(),
                fake: Some(secret.fake.clone()),
                updated: crate::vault::now(),
                ..Entry::default()
            };
            vault.put(owner, Kind::Rules, "", &secret.name, &entry)?;
            hosts.extend(secret.hosts.iter().cloned());
            secrets.push(SecretRule {
                fake: secret.fake.clone(),
                real: secret.value.clone(),
                hosts: secret.hosts.clone(),
            });
        }

        // API keys in this server's own environment.
        for login_var in &request.login_vars {
            if vars.iter().any(|(var, _)| *var == login_var.var)
                || !crate::vault::valid_var(&login_var.var)
                || login_var.hosts.is_empty()
                || login_var.hosts.iter().any(|h| h == "*")
            {
                continue;
            }
            let Some(value) = std::env::var(&login_var.var).ok().filter(|v| !v.is_empty()) else {
                continue;
            };
            let fake = named_fake_secret(&format!("env:{owner}:{}", login_var.var), &value);
            vars.push((login_var.var.clone(), fake.clone()));
            hosts.extend(login_var.hosts.iter().cloned());
            secrets.push(SecretRule {
                fake,
                real: value,
                hosts: login_var.hosts.clone(),
            });
        }

        // Logins agents left in their files.
        let mut files = Vec::new();
        for file in &request.credential_files {
            let Some(rule) = logins.iter().find(|l| l.id == file.login) else {
                continue;
            };
            if let Some((copy, inside)) =
                self.credential_copy(owner, &hash, &proxy.proxy, &vault, rule, file)
            {
                files.push((
                    copy.to_string_lossy().into_owned(),
                    inside.to_string_lossy().into_owned(),
                ));
            }
        }
        for login in &logins {
            hosts.extend(login.hosts());
        }

        let rules = ProxyRules {
            secrets,
            guards: request.guards.clone(),
            logins,
        };
        let inspects = !rules.is_empty();
        proxy.proxy.set_rules(rules);
        hosts.sort();
        hosts.dedup();
        proxy.proxy.set_allowed(hosts);
        proxy.proxy.allow_any_host(request.any_host);
        proxy.proxy.set_blocking(Blocking {
            lists: self.blocklists(&request.blocklists),
            hosts: request.blocked.clone(),
            exceptions: request.unblocked.clone(),
        });
        let bundle = inspects.then_some(proxy.ca_bundle.as_path());
        proxy
            .proxy
            .intercept_tls(bundle, false)
            .map_err(|e| format!("cannot start HTTPS inspection: {e}"))?;
        hub.approvals
            .set_always(&scope, request.always_allowed.clone());
        hub.approvals
            .set_blocked(&scope, request.always_blocked.clone());
        if let Ok(mut last) = proxy.request.lock() {
            *last = Some(request.clone());
        }
        let mut endpoint = proxy.endpoint.clone();
        endpoint.ca_bundle = inspects.then(|| proxy.ca_bundle.clone());
        // The client builds bwrap's arguments and cannot look here itself.
        endpoint.system_ca_bundles = Some(cmdterm_env::system_ca_bundles());
        let in_home = |list: &[String]| -> Vec<PathBuf> {
            let Some(home) = &self.home else {
                return Vec::new();
            };
            (list.iter())
                .filter_map(|path| home_path(home, path))
                .filter(|path| path.exists())
                .collect()
        };
        let own: Vec<PathBuf> = [&self.data, &self.dir]
            .into_iter()
            .chain(&self.hidden)
            .filter(|dir| dir.exists())
            .cloned()
            .collect();
        let mut hidden = in_home(&request.home_hidden);
        hidden.extend(
            (request.hidden.iter().map(PathBuf::from))
                .filter(|path| path.is_absolute() && path.parent().is_some() && path.exists()),
        );
        // The sockets of the server's session, such as its keyring's and
        // agents'. The sandbox gets an empty directory it may write, as
        // sandboxes on the app's machine do.
        hidden.extend(self.runtime.clone().filter(|dir| dir.is_dir()));
        // A writable path never uncovers a hidden one or this server's own
        // directories, which hold its keys and the vault.
        let covered = |path: &Path| {
            (own.iter().chain(&hidden)).any(|h| path.starts_with(h) || h.starts_with(path))
        };
        let strings = |list: Vec<PathBuf>| -> Vec<String> {
            (list.into_iter())
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        };
        let mut writable: Vec<PathBuf> = (in_home(&request.home_writable).into_iter())
            .filter(|path| !covered(path))
            .collect();
        let project_readable = self.project_folders(&request.project_readable, &own, &hidden);
        writable.extend(self.project_folders(&request.project_writable, &own, &hidden));
        let mut read_only = in_home(&request.home_read_only);
        read_only.extend(project_readable.iter().cloned());
        let read_only_files = self.stand_ins(owner, &hash, &request.files, &hidden);
        let mounted: Vec<PathBuf> = (writable.iter().chain(&own).chain(&hidden))
            .cloned()
            .collect();
        let mut readable = project_readable;
        let mut redirects = Vec::new();
        if let Some((state_dir, state)) = self.own_state(owner, &hash, &mounted) {
            readable.extend(cmdterm_env::state_entries(&state, &mounted));
            redirects.push((
                state_dir.to_string_lossy().into_owned(),
                state.to_string_lossy().into_owned(),
            ));
        }
        let (hidden_dirs, hidden_files): (Vec<PathBuf>, Vec<PathBuf>) =
            (own.into_iter().chain(hidden)).partition(|path| path.is_dir());
        Ok(SandboxGrant {
            proxy: endpoint.without_token(),
            bridge,
            vars,
            files,
            read_only_files,
            writable: strings(writable),
            read_only: strings(read_only),
            readable: strings(readable),
            project_folders: true,
            hidden_dirs: strings(hidden_dirs),
            hidden_files: strings(hidden_files),
            redirects,
            scope,
        })
    }

    /// The state directory the project's sandboxes write in place of this
    /// server's, and the server's. Some programs do not start without one
    /// they can write, such as ble.sh. `None` where the sandbox may write
    /// the server's, does not see it, or cannot get another: `mounted` are
    /// the paths it writes or that are hidden from it.
    fn own_state(
        &self,
        owner: &str,
        hash: &str,
        mounted: &[PathBuf],
    ) -> Option<(PathBuf, PathBuf)> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let state = std::fs::canonicalize(self.state.as_ref()?).ok()?;
        if !state.is_dir() || mounted.iter().any(|path| state.starts_with(path)) {
            return None;
        }
        let own = self.data.join(owner).join(hash).join("state");
        crate::create_private_dir(&own).ok()?;
        Some((own, state))
    }

    /// The project folders of `list` that apply here, by their real paths:
    /// absolute ones and `~/` ones in the home directory that exist, as
    /// [`SandboxRequest::project_writable`] describes. `own` are this
    /// server's directories and `hidden` the request's hidden paths. A
    /// folder may be a hidden path, which it then shows, but not hold one.
    fn project_folders(
        &self,
        list: &[String],
        own: &[PathBuf],
        hidden: &[PathBuf],
    ) -> Vec<PathBuf> {
        let real = |path: &PathBuf| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let own: Vec<PathBuf> = own.iter().flat_map(|p| [p.clone(), real(p)]).collect();
        let hidden: Vec<PathBuf> = hidden.iter().flat_map(|p| [p.clone(), real(p)]).collect();
        let mut folders: Vec<PathBuf> = Vec::new();
        for entry in list {
            let path = match entry.strip_prefix("~/") {
                Some(rest) => match &self.home {
                    Some(home) => home_path(home, rest.trim_end_matches('/')),
                    None => None,
                },
                None if entry.starts_with('/') => Some(PathBuf::from(entry)),
                None => None,
            };
            let Some(path) = path.and_then(|path| std::fs::canonicalize(path).ok()) else {
                continue;
            };
            let mine = (own.iter()).any(|dir| dir.starts_with(&path) || path.starts_with(dir));
            let holds_hidden = (hidden.iter()).any(|h| *h != path && h.starts_with(&path));
            if !mine && !holds_hidden && !folders.contains(&path) {
                folders.push(path);
            }
        }
        folders
    }

    /// The proxy of one project of `owner`, started the first time with the
    /// logins the vault keeps for the key.
    fn proxy(
        &self,
        owner: &str,
        scope: &str,
        hash: &str,
        hub: &Arc<Hub>,
        vault: &Arc<Vault>,
    ) -> Result<Arc<ProjectProxy>, String> {
        let mut projects = self.projects.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(proxy) = projects.get(scope) {
            return Ok(Arc::clone(proxy));
        }
        let dir = self.dir.join(owner).join(hash);
        crate::create_private_dir(&dir).map_err(|e| e.to_string())?;
        let proxy = NetworkProxy::start(&dir.join("main.sock"), Vec::new())
            .map_err(|e| format!("cannot start the proxy: {e}"))?;
        let endpoint = proxy
            .endpoint_for(scope, &dir.join("proxy.sock"))
            .map_err(|e| format!("cannot start the proxy: {e}"))?;
        proxy.set_approvals(Some(Arc::clone(&hub.approvals)));
        let opener_hub = Arc::downgrade(hub);
        proxy.set_opener(Some(Arc::new(move |scope, link| {
            opener_hub
                .upgrade()
                .ok_or_else(|| "no client".to_owned())?
                .open_link(scope, link)
        })));
        let signer_hub = Arc::downgrade(hub);
        let wait = Duration::from_secs(self.sign_wait.load(Ordering::Relaxed));
        proxy.set_remote_signer(Some(Arc::new(move |job: &SignJob, scope: Option<&str>| {
            signer_hub.upgrade()?.sign(job, scope, wait)
        })));
        proxy.set_login_scope(Some(owner));
        for (scope, name, entry) in vault.list(owner, Kind::Login, Some(owner))? {
            if let Some(token) = token_of(&scope, &name, &entry) {
                proxy.learn(&token);
            }
        }
        // A login in one project's sandbox is the key's login in all.
        let sink_vault = Arc::clone(vault);
        let sink_owner = owner.to_owned();
        let peers = self.peers(owner);
        proxy.set_login_sink(Some(Arc::new(move |token: &LoginToken| {
            let entry = Entry {
                value: token.real.clone(),
                hosts: token.hosts.clone(),
                fake: Some(token.fake.clone()),
                updated: crate::vault::now(),
                ..Entry::default()
            };
            let name = format!("{}:{}", token.login, token.field);
            let _ = sink_vault.put(&sink_owner, Kind::Login, &sink_owner, &name, &entry);
            for peer in peers() {
                peer.proxy.learn(token);
            }
        })));
        let proxy = Arc::new(ProjectProxy {
            proxy,
            endpoint,
            ca_bundle: dir.join("ca.pem"),
            request: Mutex::new(None),
        });
        projects.insert(scope.to_owned(), Arc::clone(&proxy));
        Ok(proxy)
    }

    /// Writes the request's stand-in files into the project's directory,
    /// each under a name of its content, so a running sandbox's file never
    /// changes under it.
    fn stand_ins(
        &self,
        owner: &str,
        hash: &str,
        files: &[(String, String)],
        hidden: &[PathBuf],
    ) -> Vec<(String, String)> {
        let dir = self.dir.join(owner).join(hash).join("files");
        let mut out = Vec::new();
        for (inside, content) in files.iter().take(64) {
            let inside = match (inside.strip_prefix("~/"), &self.home) {
                (Some(rest), Some(home)) => match home_path(home, rest) {
                    Some(path) => path,
                    None => continue,
                },
                (None, _) if inside.starts_with('/') => PathBuf::from(inside),
                _ => continue,
            };
            if content.len() > MAX_CREDENTIAL_FILE as usize
                || !stand_in_place(&inside, self.home.as_deref(), hidden)
                || crate::create_private_dir(&dir).is_err()
            {
                continue;
            }
            let name = project_hash(&format!("{}\0{content}", inside.display()));
            let path = dir.join(name);
            if !path.exists() {
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                let written = crate::sys::mode(&mut options, 0o600)
                    .open(&path)
                    .and_then(|mut f| std::io::Write::write_all(&mut f, content.as_bytes()));
                if written.is_err() {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
            }
            out.push((
                path.to_string_lossy().into_owned(),
                inside.to_string_lossy().into_owned(),
            ));
        }
        out
    }

    /// Applies a client's change of the vault to the proxies that run: a
    /// project's secrets apply to its sandboxes at once, a deleted login
    /// stops working in every sandbox of the key.
    pub fn changed(&self, owner: &str, kind: Kind, scope: &str, name: &str) {
        match kind {
            Kind::Secret => {
                let key = format!("{owner}:{}", project_hash(scope));
                let proxy = self.projects.lock().ok().and_then(|p| p.get(&key).cloned());
                let request = proxy.and_then(|p| p.request.lock().ok().and_then(|r| r.clone()));
                if let Some(request) = request {
                    let _ = self.prepare(owner, &request);
                }
            }
            Kind::Login => {
                let login = name.split_once(':').map_or(name, |(login, _)| login);
                for proxy in (self.peers(owner))() {
                    proxy.proxy.forget_login(Some(owner), login);
                }
            }
            Kind::Rules => {}
        }
    }

    /// Stops every proxy and removes their sockets.
    pub fn stop(&self) {
        if let Ok(mut projects) = self.projects.lock() {
            projects.clear();
        }
        if let Ok(mut forwards) = self.forwards.lock() {
            forwards.clear();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    /// A function that lists the proxies of `owner`'s projects.
    fn peers(&self, owner: &str) -> impl Fn() -> Vec<Arc<ProjectProxy>> + Send + Sync + 'static {
        let prefix = format!("{owner}:");
        let registry = Arc::downgrade(&self.projects);
        move || {
            let Some(registry) = registry.upgrade() else {
                return Vec::new();
            };
            let map = registry.lock().unwrap_or_else(|e| e.into_inner());
            map.iter()
                .filter(|(scope, _)| scope.starts_with(&prefix))
                .map(|(_, proxy)| Arc::clone(proxy))
                .collect()
        }
    }

    /// The copy of an agent's credential file that sandboxes of `scope`
    /// get in its place, as (copy, path in the sandbox). The first time,
    /// the copy is the host's file with its tokens taken into the vault and
    /// fakes in their place; later the copy stays, with what agents in the
    /// sandboxes wrote to it. The host's file never changes, so agents
    /// outside sandboxes keep working. `None` when there is no file or it
    /// is not JSON.
    fn credential_copy(
        &self,
        owner: &str,
        hash: &str,
        proxy: &NetworkProxy,
        vault: &Vault,
        rule: &LoginRule,
        file: &CredentialFile,
    ) -> Option<(PathBuf, PathBuf)> {
        let home = self.home.as_deref()?;
        let inside = home_path(home, &file.path)?;
        let copy = self
            .data
            .join(owner)
            .join(hash)
            .join("home")
            .join(&file.path);
        // bwrap binds the copy over the file, which must be there.
        if !inside.is_file() {
            return None;
        }
        if copy.is_file() {
            return Some((copy, inside));
        }
        let meta = std::fs::metadata(&inside).ok()?;
        if !meta.is_file() || meta.len() > MAX_CREDENTIAL_FILE {
            return None;
        }
        let text = zeroize::Zeroizing::new(std::fs::read_to_string(&inside).ok()?);
        let mut json = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        for (pointer, field) in &file.fields {
            let pointer = format!("/{}", pointer.replace('.', "/"));
            let Some(slot) = json.pointer_mut(&pointer) else {
                continue;
            };
            let Some(real) = slot.as_str().filter(|v| !v.is_empty()).map(str::to_owned) else {
                continue;
            };
            let name = login_fake_name(Some(owner), &rule.id, field);
            let token = LoginToken {
                scope: Some(owner.to_owned()),
                login: rule.id.clone(),
                field: field.clone(),
                fake: login_fake(&name, &real),
                real,
                hosts: rule.hosts(),
            };
            let entry = Entry {
                value: token.real.clone(),
                hosts: token.hosts.clone(),
                fake: Some(token.fake.clone()),
                updated: crate::vault::now(),
                ..Entry::default()
            };
            vault
                .put(
                    owner,
                    Kind::Login,
                    owner,
                    &format!("{}:{field}", rule.id),
                    &entry,
                )
                .ok()?;
            proxy.learn(&token);
            *slot = serde_json::Value::String(token.fake.clone());
        }
        let mut out = serde_json::to_vec_pretty(&json).ok()?;
        out.push(b'\n');
        crate::create_private_dir(copy.parent()?).ok()?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut written = crate::sys::mode(&mut options, 0o600).open(&copy).ok()?;
        std::io::Write::write_all(&mut written, &out).ok()?;
        Some((copy, inside))
    }

    /// The blocklists of `specs`, downloaded once and cached in memory
    /// and in the sandbox directory. A list no URL answers for is skipped
    /// unless a cached copy is there.
    fn blocklists(&self, specs: &[BlocklistSpec]) -> Vec<Arc<Blocklist>> {
        let mut out = Vec::new();
        for spec in specs {
            if let Some(list) = self
                .lists
                .lock()
                .ok()
                .and_then(|lists| lists.get(&spec.id).cloned())
            {
                out.push(list);
                continue;
            }
            let safe: String = (spec.id.chars())
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let cache = self.dir.join("blocklists").join(format!("{safe}.txt"));
            let fresh = std::fs::metadata(&cache)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age < Duration::from_secs(spec.max_age.max(3600)));
            let text = if fresh {
                std::fs::read_to_string(&cache).ok()
            } else {
                download(&spec.urls)
                    .inspect(|text| {
                        let _ = crate::create_private_dir(&self.dir.join("blocklists"));
                        let _ = std::fs::write(&cache, text);
                    })
                    .or_else(|| std::fs::read_to_string(&cache).ok())
            };
            if let Some(text) = text {
                let list = Arc::new(Blocklist::parse(spec.id.clone(), &text));
                if let Ok(mut lists) = self.lists.lock() {
                    lists.insert(spec.id.clone(), Arc::clone(&list));
                }
                out.push(list);
            }
        }
        out
    }
}

/// `relative` in `home`, when it stays there.
fn home_path(home: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    let normal = !relative.as_os_str().is_empty()
        && relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    normal.then(|| home.join(relative))
}

/// Whether bwrap can mount a stand-in over `inside`: a file that exists,
/// or one in a hidden directory, whose tmpfs takes it. A missing file in a
/// home directory that exists is created empty, mode 0600, which reads as
/// no file to the programs that look for it; elsewhere it is left out.
fn stand_in_place(inside: &Path, home: Option<&Path>, hidden: &[PathBuf]) -> bool {
    if inside.is_file() {
        return true;
    }
    if inside.exists() {
        return false;
    }
    if (hidden.iter()).any(|dir| dir.is_dir() && inside.starts_with(dir)) {
        return true;
    }
    let Some(parent) = inside.parent() else {
        return false;
    };
    if !home.is_some_and(|home| inside.starts_with(home)) || !parent.is_dir() {
        return false;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    crate::sys::mode(&mut options, 0o600).open(inside).is_ok()
}

/// A short name for a project root, for paths and scopes.
fn project_hash(project: &str) -> String {
    let digest = Sha3_256::digest(project.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The first of `urls` that answers, as text.
fn download(urls: &[String]) -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    for url in urls.iter().filter(|url| url.starts_with("https://")) {
        let Ok(mut response) = agent.get(url).call() else {
            continue;
        };
        let mut text = String::new();
        let read = response
            .body_mut()
            .as_reader()
            .take(MAX_BLOCKLIST)
            .read_to_string(&mut text);
        if read.is_ok() {
            return Some(text);
        }
    }
    None
}

/// A login token as the vault keeps it, named `<login>:<field>`.
fn token_of(scope: &str, name: &str, entry: &Entry) -> Option<LoginToken> {
    let (login, field) = name.split_once(':')?;
    Some(LoginToken {
        scope: Some(scope.to_owned()),
        login: login.to_owned(),
        field: field.to_owned(),
        fake: entry.fake.clone()?,
        real: entry.value.clone(),
        hosts: entry.hosts.clone(),
    })
}

struct PrepareChannel {
    id: u32,
    owner: String,
    sandboxes: Arc<Sandboxes>,
    input: Vec<u8>,
    out: Option<Outbox>,
}

impl Channel for PrepareChannel {
    fn input(&mut self, data: Vec<u8>) {
        if self.input.len() + data.len() <= MAX_REQUEST {
            self.input.extend_from_slice(&data);
        } else {
            self.input.clear();
            self.input.push(0);
        }
    }

    fn close_input(&mut self) {
        let Some(out) = self.out.take() else {
            return;
        };
        let input = zeroize::Zeroizing::new(std::mem::take(&mut self.input));
        let answer = serde_json::from_slice::<SandboxRequest>(&input)
            .map_err(|e| format!("not a sandbox request: {e}"))
            .and_then(|request| self.sandboxes.prepare(&self.owner, &request))
            .and_then(|grant| serde_json::to_vec(&grant).map_err(|e| e.to_string()));
        match answer {
            Ok(json) => {
                let _ = out.send(Msg::Data(self.id, json));
                let _ = out.send(Msg::Exit(self.id, 0));
            }
            Err(error) => {
                let _ = out.send(Msg::Stderr(self.id, format!("{error}\n").into_bytes()));
                let _ = out.send(Msg::Exit(self.id, 1));
            }
        }
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        self.out = None;
    }
}

struct EventsChannel {
    hub: Arc<Hub>,
    key: u64,
    input: Vec<u8>,
}

impl Channel for EventsChannel {
    fn input(&mut self, data: Vec<u8>) {
        self.input.extend_from_slice(&data);
        while let Some(at) = self.input.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.input.drain(..=at).collect();
            if let Ok(hello) = serde_json::from_slice::<Hello>(&line) {
                if hello.hello.sign {
                    (self.hub.signers.lock().unwrap_or_else(|e| e.into_inner())).insert(self.key);
                    self.hub.send_signing();
                }
                if hello.hello.agent {
                    (self.hub.agents.lock().unwrap_or_else(|e| e.into_inner())).insert(self.key);
                    self.hub.send_agent();
                }
                continue;
            }
            if let Ok(signed) = serde_json::from_slice::<Signed>(&line) {
                self.hub.finish(signed.signed, signed.output);
                continue;
            }
            if let Ok(answer) = serde_json::from_slice::<AgentAnswer>(&line) {
                self.hub.agent.finish(answer.agent, answer.message);
                continue;
            }
            let Ok(answer) = serde_json::from_slice::<Answer>(&line) else {
                continue;
            };
            self.hub.answer(&answer);
        }
        if self.input.len() > MAX_CLIENT_LINE {
            self.input.clear();
        }
    }

    fn close_input(&mut self) {}

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        if let Ok(mut listeners) = self.hub.listeners.lock() {
            listeners.retain(|(key, _)| *key != self.key);
        }
        if let Ok(mut signers) = self.hub.signers.lock() {
            signers.remove(&self.key);
        }
        if let Ok(mut agents) = self.hub.agents.lock() {
            agents.remove(&self.key);
        }
    }
}

impl Drop for EventsChannel {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The client side of [`PROGRAM`].
pub mod client {
    use super::{PROGRAM, SandboxGrant, SandboxRequest};
    use cmdterm_env::Environment;

    /// Asks the server of `env` for a sandbox's proxy. `Ok(None)` when the
    /// server has no sandbox service: an older server, or one without a vault.
    pub fn prepare(
        env: &Environment,
        request: &SandboxRequest,
    ) -> Result<Option<SandboxGrant>, String> {
        let input =
            zeroize::Zeroizing::new(serde_json::to_vec(request).map_err(|e| e.to_string())?);
        match env.command(PROGRAM).stdout_with_input(&input) {
            Ok(out) => serde_json::from_slice(&out)
                .map(Some)
                .map_err(|e| e.to_string()),
            Err(cmdterm_env::CommandError::Failed { stderr, .. })
                if stderr.contains("unknown program")
                    || stderr.contains("No such file")
                    || stderr.contains("not found") =>
            {
                Ok(None)
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::vault::LocalVault;

    pub(crate) fn sandboxes(dir: &Path) -> Arc<Sandboxes> {
        let vault = LocalVault::open(&dir.join("vault.redb"), &dir.join("vault.key")).unwrap();
        Arc::new(Sandboxes {
            vault: Some(Arc::new(Vault::Local(vault))),
            vault_error: None,
            dir: dir.join("run"),
            data: dir.join("data"),
            hidden: vec![dir.join("keys")],
            home: Some(dir.join("home")),
            runtime: Some(dir.join("runtime")),
            state: Some(dir.join("home/.local/state")),
            bridge: Some(vec!["/bin/true".into()]),
            projects: Arc::default(),
            hubs: Mutex::default(),
            lists: Mutex::default(),
            sign_wait: AtomicU64::new(1),
            forwards: Mutex::default(),
        })
    }

    #[test]
    fn project_folders_resolve_on_the_server_and_skip_its_own_directories() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        for made in [
            "home/shared",
            "home/.ssh",
            "home/src",
            "keys/sub",
            "srv/data",
        ] {
            std::fs::create_dir_all(dir.path().join(made)).unwrap();
        }
        std::fs::write(dir.path().join("home/.ssh/known_hosts"), "").unwrap();
        let real = |p: &str| {
            std::fs::canonicalize(dir.path().join(p))
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        let absolute = |p: &str| dir.path().join(p).to_string_lossy().into_owned();
        let request = SandboxRequest {
            project: "/srv/p".into(),
            home_hidden: vec![".ssh".into()],
            project_writable: vec![
                "~/shared/".into(),
                absolute("srv/data"),
                // Holds the hidden `.ssh`, lies in the keys, holds them,
                // is missing, is relative or climbs out of the home.
                "~/".into(),
                absolute("keys/sub"),
                absolute(""),
                "~/missing".into(),
                "relative".into(),
                "~/../srv".into(),
            ],
            project_readable: vec!["~/.ssh/known_hosts".into(), "~/src".into()],
            ..SandboxRequest::default()
        };
        let grant = sandboxes.prepare("o", &request).unwrap();
        assert!(grant.project_folders);
        assert_eq!(grant.writable, [real("home/shared"), real("srv/data")]);
        let readable = [real("home/.ssh/known_hosts"), real("home/src")];
        assert_eq!(grant.readable, readable);
        assert_eq!(grant.read_only, readable);
    }

    /// Hidden paths outside the home directory, from the settings of a
    /// desktop that shares the project.
    #[test]
    fn absolute_hidden_paths_are_hidden_and_never_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        std::fs::create_dir_all(dir.path().join("srv/private")).unwrap();
        let absolute = |p: &str| dir.path().join(p).to_string_lossy().into_owned();
        let request = SandboxRequest {
            project: "/srv/p".into(),
            hidden: vec![
                absolute("srv/private"),
                "/".into(),
                "relative".into(),
                absolute("srv/missing"),
            ],
            project_writable: vec![absolute("srv/private")],
            ..SandboxRequest::default()
        };
        let grant = sandboxes.prepare("o", &request).unwrap();
        assert!(grant.hidden_dirs.contains(&absolute("srv/private")));
        for left_out in ["/", "relative", &absolute("srv/missing")] {
            assert!(!grant.hidden_dirs.iter().any(|dir| dir == left_out));
        }
    }

    /// As on the app's own machine, programs in a sandbox get an empty
    /// runtime directory and a state directory they can write.
    #[cfg(target_os = "linux")]
    #[test]
    fn sandboxes_get_a_runtime_and_a_state_directory_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        for made in [
            "runtime",
            "home/.local/state/mise",
            "home/.local/state/blesh",
        ] {
            std::fs::create_dir_all(dir.path().join(made)).unwrap();
        }
        let request = SandboxRequest {
            project: "/srv/p".into(),
            ..SandboxRequest::default()
        };
        let grant = sandboxes.prepare("o", &request).unwrap();
        let absolute = |p: &str| dir.path().join(p).to_string_lossy().into_owned();
        assert!(grant.hidden_dirs.contains(&absolute("runtime")));
        let state = std::fs::canonicalize(dir.path().join("home/.local/state")).unwrap();
        let mise = state.join("mise").to_string_lossy().into_owned();
        assert_eq!(grant.readable, [mise]);
        let [(own, inside)] = grant.redirects.as_slice() else {
            panic!("{:?}", grant.redirects);
        };
        assert_eq!(Path::new(inside), state);
        assert!(own.starts_with(&absolute("data/o")) && Path::new(own).is_dir());

        // One the sandbox may write stays the server's.
        let request = SandboxRequest {
            home_writable: vec![".local/state".into()],
            ..request
        };
        assert!(
            sandboxes
                .prepare("o", &request)
                .unwrap()
                .redirects
                .is_empty()
        );
    }

    fn claude() -> LoginRule {
        LoginRule {
            id: "claude-code".into(),
            token_hosts: vec!["console.anthropic.com".into()],
            token_paths: vec!["/v1/oauth/token".into()],
            fields: vec!["access_token".into(), "refresh_token".into()],
            api_hosts: vec!["api.anthropic.com".into()],
        }
    }

    #[test]
    fn sandboxes_get_fakes_of_every_secret_and_the_vault_keeps_the_real_ones() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        let vault = sandboxes.vault().unwrap();
        let secret = Entry {
            value: "sk-project-real".into(),
            hosts: vec!["api.example".into()],
            var: Some("API_KEY".into()),
            ..Entry::default()
        };
        vault
            .put("o", Kind::Secret, "/srv/p", "api", &secret)
            .unwrap();
        let credentials = dir.path().join("home/.claude/.credentials.json");
        std::fs::create_dir_all(credentials.parent().unwrap()).unwrap();
        let host_file = r#"{"claudeAiOauth":{"accessToken":"at-real","refreshToken":"rt-real","scopes":["x"]}}"#;
        std::fs::write(&credentials, host_file).unwrap();
        let request = SandboxRequest {
            project: "/srv/p".into(),
            allowed_hosts: vec!["github.com".into()],
            logins: vec![claude()],
            credential_files: vec![CredentialFile {
                path: ".claude/.credentials.json".into(),
                login: "claude-code".into(),
                fields: vec![
                    ("claudeAiOauth.accessToken".into(), "access_token".into()),
                    ("claudeAiOauth.refreshToken".into(), "refresh_token".into()),
                ],
            }],
            secrets: vec![RuleSecret {
                name: "npm:1".into(),
                fake: "npm_fake_token".into(),
                value: "npm-real".into(),
                hosts: vec!["registry.npmjs.org".into()],
            }],
            ..SandboxRequest::default()
        };
        std::fs::create_dir_all(dir.path().join("keys")).unwrap();
        let request = SandboxRequest {
            home_writable: vec![
                ".claude".into(),
                ".missing".into(),
                "../escape".into(),
                ".ssh".into(),
            ],
            home_read_only: vec![".claude/settings.json".into()],
            home_hidden: vec![".ssh".into(), ".netrc".into(), ".gone".into()],
            files: vec![
                (
                    "~/.npmrc".into(),
                    "//registry.npmjs.org/:_authToken=npm_fake_token\n".into(),
                ),
                ("~/.ssh/config".into(), "Host x\n".into()),
                ("/nonexistent-dir/file".into(), "x".into()),
            ],
            ..request
        };
        std::fs::create_dir_all(dir.path().join("home/.ssh")).unwrap();
        std::fs::write(dir.path().join("home/.netrc"), "machine x password real").unwrap();
        let grant = sandboxes.prepare("o", &request).unwrap();
        let json = serde_json::to_string(&grant).unwrap();
        let claude_dir = dir
            .path()
            .join("home/.claude")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            grant.writable,
            [claude_dir],
            "only existing paths in the home"
        );
        assert!(grant.read_only.is_empty(), "settings.json does not exist");
        // A missing file in the home gets an empty one to mount over; one
        // in a hidden directory lands on its tmpfs; one elsewhere is left
        // out.
        let [(stand_in, npmrc), (_, ssh_config)] = grant.read_only_files.as_slice() else {
            panic!("{:?}", grant.read_only_files);
        };
        assert_eq!(Path::new(npmrc), dir.path().join("home/.npmrc"));
        assert_eq!(std::fs::read(dir.path().join("home/.npmrc")).unwrap(), b"");
        assert_eq!(Path::new(ssh_config), dir.path().join("home/.ssh/config"));
        assert!(!dir.path().join("home/.ssh/config").exists());
        let in_home = |p: &str| {
            dir.path()
                .join("home")
                .join(p)
                .to_string_lossy()
                .into_owned()
        };
        assert!(grant.hidden_dirs.contains(&in_home(".ssh")));
        assert_eq!(grant.hidden_files, [in_home(".netrc")]);
        assert!(
            std::fs::read_to_string(stand_in)
                .unwrap()
                .contains("npm_fake_token")
        );
        for hidden in ["keys", "data", "run"] {
            let hidden = dir.path().join(hidden).to_string_lossy().into_owned();
            assert!(
                grant.hidden_dirs.contains(&hidden),
                "{hidden} {:?}",
                grant.hidden_dirs
            );
        }
        for real in ["sk-project-real", "at-real", "rt-real", "npm-real"] {
            assert!(!json.contains(real), "{real} reached the client: {json}");
        }
        let fake = grant
            .vars
            .iter()
            .find(|(var, _)| var == "API_KEY")
            .unwrap()
            .1
            .clone();
        assert_ne!(fake, "sk-project-real");
        assert_eq!(grant.bridge, vec!["/bin/true".to_owned()]);
        assert!(
            grant.proxy.ca_bundle.is_some(),
            "secrets need HTTPS inspection"
        );
        assert_eq!(
            grant.proxy.system_ca_bundles,
            Some(cmdterm_env::system_ca_bundles())
        );

        // The sandbox gets a copy with fakes; the host's file stays.
        assert_eq!(std::fs::read_to_string(&credentials).unwrap(), host_file);
        let [(copy, inside)] = grant.files.as_slice() else {
            panic!("one credential file: {:?}", grant.files);
        };
        assert_eq!(Path::new(inside), credentials);
        let copied = std::fs::read_to_string(copy).unwrap();
        assert!(
            !copied.contains("at-real") && !copied.contains("rt-real"),
            "{copied}"
        );
        assert!(copied.contains("scopes"), "other fields stay: {copied}");
        let logins = vault.list("o", Kind::Login, Some("o")).unwrap();
        let mut values: Vec<&str> = logins.iter().map(|(_, _, e)| e.value.as_str()).collect();
        values.sort();
        assert_eq!(values, ["at-real", "rt-real"]);
        assert!(copied.contains(logins[0].2.fake.as_deref().unwrap()));
        let rules = vault.get("o", Kind::Rules, "", "npm:1").unwrap().unwrap();
        assert_eq!(rules.value, "npm-real");

        // Again, and in another project: the same fakes, the same copy.
        let again = sandboxes.prepare("o", &request).unwrap();
        assert_eq!(again.vars, grant.vars);
        assert_eq!(again.files, grant.files);
        let other = SandboxRequest {
            project: "/srv/q".into(),
            ..request.clone()
        };
        let other = sandboxes.prepare("o", &other).unwrap();
        assert!(
            !other.vars.iter().any(|(var, _)| var == "API_KEY"),
            "secrets are per project"
        );
        assert_ne!(other.scope, grant.scope);

        // Another key shares nothing.
        let stranger = sandboxes
            .prepare(
                "x",
                &SandboxRequest {
                    credential_files: Vec::new(),
                    ..request.clone()
                },
            )
            .unwrap();
        assert!(stranger.vars.is_empty());
        assert!(vault.list("x", Kind::Login, None).unwrap().is_empty());

        sandboxes.changed("o", Kind::Login, "o", "claude-code:access_token");
        assert!(
            sandboxes
                .prepare(
                    "o",
                    &SandboxRequest {
                        project: "relative".into(),
                        ..SandboxRequest::default()
                    }
                )
                .is_err()
        );
        sandboxes.stop();
        assert!(!dir.path().join("run").exists());
    }

    /// Questions of the serving app's own sandboxes show in the app and on
    /// the devices that use them, and either may answer.
    #[test]
    fn the_apps_questions_reach_the_devices_in_its_sandboxes() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        let app = Arc::new(Approvals::new(|| {}));
        for _ in 0..2 {
            sandboxes.share_questions("o", &app, "3".into(), "/srv/p".into());
        }
        let (tx, rx) = mpsc::sync_channel(64);
        let mut channel = sandboxes.events(7, "o", tx);
        let next = || match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Msg::Data(7, line) => match serde_json::from_slice(&line).unwrap() {
                Event::Pending { approvals } => approvals,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        };
        assert!(next().is_empty());
        let guard = cmdterm_env::builtin_guards().remove(0);
        let ask = |scope: &'static str, target: &'static str| {
            let (app, guard) = (Arc::clone(&app), guard.clone());
            std::thread::spawn(move || app.ask(&guard, Some(scope), "h", "OPEN", target))
        };
        let answer = |id: u64, done: bool| {
            let answer = Answer {
                id,
                allow: true,
                session: false,
                done,
            };
            format!("{}\n", serde_json::to_string(&answer).unwrap()).into_bytes()
        };

        // Another project's stays in the app.
        let other = ask("4", "/other");
        assert!(next().is_empty());
        let asked = ask("3", "/a");
        let shown = next();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].project.as_deref(), Some("/srv/p"));
        assert_eq!(shown[0].target, "/a");
        channel.input(answer(shown[0].id, false));
        assert!(asked.join().unwrap());
        assert!(next().is_empty());
        assert!(!app.take_done(&guard.id, Some("3"), "/a"));

        // Not even its id opens the other project's question.
        let hidden = app.pending()[0].id;
        channel.input(answer(hidden | APP_QUESTION, false));
        assert_eq!(app.pending().len(), 1);
        app.answer(hidden, false);
        assert!(!other.join().unwrap());
        assert!(next().is_empty());

        // The device did it, such as opening a link, so the app does not.
        let asked = ask("3", "/b");
        channel.input(answer(next()[0].id, true));
        assert!(asked.join().unwrap());
        assert!(app.take_done(&guard.id, Some("3"), "/b"));
        assert!(!app.take_done(&guard.id, Some("3"), "/b"));

        // Answered in the app, it leaves the device's list.
        assert!(next().is_empty());
        let asked = ask("3", "/c");
        assert_eq!(next().len(), 1);
        app.answer(app.pending()[0].id, false);
        assert!(!asked.join().unwrap());
        assert!(next().is_empty());
    }

    #[test]
    fn questions_reach_the_clients_of_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        let (tx, rx) = mpsc::sync_channel(16);
        let channel = sandboxes.events(7, "o", tx);
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Msg::Data(7, line) => {
                let event: Event = serde_json::from_slice(&line).unwrap();
                assert_eq!(
                    event,
                    Event::Pending {
                        approvals: Vec::new()
                    }
                );
            }
            other => panic!("{other:?}"),
        }
        let hub = sandboxes.hub("o");
        hub.open_link(None, "https://example.com/login").unwrap();
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Msg::Data(7, line) => {
                assert!(String::from_utf8_lossy(&line).contains("example.com/login"))
            }
            other => panic!("{other:?}"),
        }
        assert!(
            sandboxes
                .hub("x")
                .open_link(None, "https://example.com")
                .is_err()
        );
        drop(channel);
        assert!(
            hub.open_link(None, "https://example.com").is_err(),
            "the listener left"
        );
    }

    /// The next `Event::Signing` line on `rx` with a job, skipping others.
    fn next_jobs(rx: &mpsc::Receiver<Msg>) -> Vec<WireSign> {
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Msg::Data(_, line) => {
                    if let Ok(Event::Signing { jobs }) = serde_json::from_slice(&line)
                        && !jobs.is_empty()
                    {
                        return jobs;
                    }
                }
                other => panic!("{other:?}"),
            }
        }
    }

    fn job() -> SignJob {
        SignJob {
            head: "SIGN openpgp HTTP/1.1\r\nSign-Action: sign\r\nSign-Key: K\r\n\r\n".into(),
            input: b".\0\0\0\0".to_vec(),
            home: Some("/home/s".into()),
        }
    }

    #[test]
    fn signatures_wait_for_a_client_that_signs() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxes = sandboxes(dir.path());
        let hub = sandboxes.hub("o");
        let wait = Duration::from_secs(10);

        // Nobody is connected: the job waits, and a client that connects
        // later and signs gets it.
        let waiting = {
            let hub = Arc::clone(&hub);
            std::thread::spawn(move || hub.sign(&job(), None, wait))
        };
        while hub.signing.list().is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (tx, rx) = mpsc::sync_channel(16);
        let mut channel = sandboxes.events(7, "o", tx);
        channel.input(b"{\"hello\":{\"sign\":true}}\n".to_vec());
        let jobs = next_jobs(&rx);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job, job());
        let output = SignOutput {
            stdout: b"SIG".to_vec(),
            stderr: Vec::new(),
            code: 0,
        };
        let answer = Signed {
            signed: jobs[0].id,
            output: output.clone(),
        };
        let mut line = serde_json::to_vec(&answer).unwrap();
        line.push(b'\n');
        channel.input(line.clone());
        assert_eq!(waiting.join().unwrap(), Some(output));
        // A second answer for the same job changes nothing.
        channel.input(line);
        assert!(hub.signing.list().is_empty());

        // Without an answer the job is refused after the wait.
        let refused = hub.sign(&job(), None, Duration::from_millis(50)).unwrap();
        assert_eq!(refused.code, 2);
        assert!(String::from_utf8_lossy(&refused.stderr).contains("signs once it is connected"));
        drop(channel);

        // A client from before signing hears questions only, so this
        // server signs as before.
        let (tx, _rx) = mpsc::sync_channel(16);
        let old = sandboxes.events(8, "o", tx);
        assert_eq!(hub.sign(&job(), None, wait), None);
        drop(old);
    }
}
