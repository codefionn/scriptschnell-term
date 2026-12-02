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
//! A server without the service, or one that fails, gets the sandbox
//! remote projects had before: the server's whole network and no proxy.
//!
//! Guards there ask here: one relay per server streams the questions of
//! its sandboxes into [`Approvals`], so the approval overlay shows them as
//! it shows this machine's, and sends the answers back.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};

use cmdterm_env::{Approvals, Environment, GuardKind, GuardMode, GuardRule, SandboxPolicy};
use cmdterm_remote::sandboxes::{
    Answer, BlocklistSpec, CredentialFile, EVENTS, Event, LoginVar, RuleSecret, SandboxGrant,
    SandboxRequest,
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
    Fallback { request: u64 },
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
/// module docs. `None` when sandboxes there have no network, which needs
/// no proxy.
pub(crate) fn request(
    settings: &SandboxSettings,
    rules: &SandboxRules,
    project: &Project,
) -> Option<SandboxRequest> {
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
    home_writable.extend(settings.writable.iter().filter_map(relative));
    home_writable.extend(rules.writable.iter().filter_map(relative));
    let home_hidden = (settings.hidden.iter())
        .chain(&rules.hidden)
        .filter_map(relative)
        .collect();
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
    policy.proxy = Some(grant.proxy.clone());
    policy.bridge = Some(grant.bridge.clone());
    // Its own network namespace, which reaches out through the bridge only.
    policy.host_network = false;
    policy.vars.extend(rules.vars.iter().cloned());
    policy.vars.extend(grant.vars.iter().cloned());
    let path = |p: &String| PathBuf::from(p);
    policy.writable.extend(grant.writable.iter().map(path));
    policy.read_only.extend(grant.read_only.iter().map(path));
    policy
        .hidden_dirs
        .extend(grant.hidden_dirs.iter().map(path));
    policy
        .hidden_files
        .extend(grant.hidden_files.iter().map(path));
    (policy.files)
        .extend((grant.read_only_files.iter()).map(|(host, inside)| (path(host), path(inside))));
    (policy.synced).extend((grant.files.iter()).map(|(host, inside)| (path(host), path(inside))));
}

/// Asks the server of `env` for a sandbox. `Ok(None)` when it has no
/// sandbox service.
pub(crate) fn prepare(
    env: &Environment,
    request: &SandboxRequest,
) -> Result<Option<SandboxGrant>, String> {
    cmdterm_remote::sandboxes::client::prepare(env, request)
}

/// The relays of servers' questions, one per server while it runs.
#[derive(Default)]
pub(crate) struct Relays {
    running: Arc<Mutex<HashSet<String>>>,
}

impl Relays {
    /// Starts the relay of the server at `address` unless it runs.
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
        let running = Arc::clone(&self.running);
        let address = address.to_owned();
        std::thread::spawn(move || {
            relay(&address, &env, &approvals, &links);
            (running.lock().unwrap_or_else(PoisonError::into_inner)).remove(&address);
        });
    }
}

/// Streams the questions of the server's sandboxes until the connection
/// ends. Each question waits in [`Approvals`] on a thread of its own.
fn relay(
    address: &str,
    env: &Environment,
    approvals: &Arc<Approvals>,
    links: &Arc<crate::open_url::LinkOpener>,
) {
    let Ok(mut child) = (env.command(EVENTS).to_std())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let stdin = Arc::new(Mutex::new(stdin));
    let mut asked = HashSet::new();
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else {
            break;
        };
        let Ok(event) = serde_json::from_str::<Event>(&line) else {
            continue;
        };
        match event {
            Event::Pending { approvals: pending } => {
                for question in pending {
                    if !asked.insert(question.id) {
                        continue;
                    }
                    let (approvals, stdin) = (Arc::clone(approvals), Arc::clone(&stdin));
                    let scope = format!(
                        "remote:{address}:{}",
                        question.project.as_deref().unwrap_or_default()
                    );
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
                        let answer = Answer {
                            id: question.id,
                            allow,
                            session: false,
                        };
                        let mut line = serde_json::to_vec(&answer).unwrap_or_default();
                        line.push(b'\n');
                        let mut stdin = stdin.lock().unwrap_or_else(PoisonError::into_inner);
                        let _ = stdin.write_all(&line).and_then(|()| stdin.flush());
                    });
                }
            }
            Event::Open { project: _, link } => {
                let links = Arc::clone(links);
                std::thread::spawn(move || {
                    let _ = links.open(None, &link);
                });
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let project = state.project(id).unwrap().clone();
        let request = request(&settings, &rules, &project).unwrap();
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
            read_only: Vec::new(),
            hidden_dirs: vec!["/home/u/.config/scriptschnell-term/remote".into()],
            hidden_files: vec!["/home/u/.netrc".into()],
            scope: "k:1".into(),
        };
        let mut policy = SandboxPolicy::local(Vec::new(), &[], true);
        policy.host_network = true;
        apply(&mut policy, &grant, &rules);
        assert!(!policy.host_network && policy.proxy.is_some());
        assert_eq!(policy.bridge.as_deref(), Some(&grant.bridge[..]));
        assert!(
            policy
                .vars
                .contains(&("NPM_TOKEN".into(), "npm_fake".into()))
        );
        assert!(policy.vars.contains(&("API_KEY".into(), "fake".into())));
        assert_eq!(policy.synced.len(), 1);
        assert_eq!(policy.hidden_dirs.len(), 1);
        assert_eq!(policy.hidden_files, [PathBuf::from("/home/u/.netrc")]);
    }
}
