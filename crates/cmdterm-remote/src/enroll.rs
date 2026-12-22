//! Joining a person's account: pairing codes and single sign-on.
//!
//! A machine whose key the server does not know yet may still log in as a
//! guest while the server waits for a pairing code or offers single
//! sign-on ([`crate::keys::KeyOptions::guest`]). A guest may open only the
//! channels here. Once one succeeds, the key is a device of an account
//! ([`crate::accounts`]) and logs in as that person from then on.
//!
//! - [`PAIR`] `start`, then `finish`: the SPAKE2 exchange of
//!   [`crate::pairing`] over the code the user typed. It proves both sides
//!   know the code and binds both keys, so the client trusts the server's
//!   key without comparing fingerprints, and the server adds the client's.
//!   Between two desktops trust goes both ways: each lists the other in
//!   its machine book and lets it in as the owner.
//! - [`LOGIN`] `methods`, `oidc`: the OpenID Connect device flow of
//!   [`crate::oidc`]. The first line of output says where to log in, the
//!   second, once the person did, which account the key joined.
//! - [`ACCOUNT`] `info`, `machines`, `invite`, `remove-device`: for
//!   devices of an account only.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::Paths;
use crate::accounts::{self, Accounts};
use crate::book::{self, Book, Kind, Machine};
use crate::exec::{Channel, Outbox};
use crate::keys::{self, HostTrust, PublicKey};
use crate::pairing::{self, CodeStore};
use crate::proto::Msg;

pub const PAIR: &str = "cmdterm-remote:pair";
pub const LOGIN: &str = "cmdterm-remote:login";
pub const ACCOUNT: &str = "cmdterm-remote:account";

/// How long a pairing code made in the app or with `invite` lasts.
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long the server keeps a started exchange for its `finish`.
const PENDING_FOR: Duration = Duration::from_secs(60);
/// Most input one of these channels takes.
const MAX_INPUT: usize = 64 * 1024;

/// What one side tells the other about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerInfo {
    pub name: String,
    pub kind: Kind,
    /// Addresses it answers on, `host:port`. A client that does not serve
    /// sends none.
    pub addresses: Vec<String>,
    /// The person's name, between desktops.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairStart {
    /// The public part of the code, which picks the waiting code.
    pub id: String,
    pub msg: String,
    pub device: PeerInfo,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairReply {
    pub msg: String,
    pub confirm: String,
    pub ticket: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairFinish {
    pub ticket: String,
    pub confirm: String,
}

/// The account a key belongs to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: String,
    pub name: String,
}

/// What a successful pairing or login answers.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Joined {
    pub account: AccountInfo,
    pub server: PeerInfo,
    /// The owner's other desktops, when the server is a desktop.
    pub machines: Vec<Machine>,
}

/// What [`ACCOUNT`] `machines` answers: the owner's desktops, and the ones
/// that are not theirs any more.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineList {
    pub machines: Vec<Machine>,
    pub removed: Vec<book::Removed>,
}

/// How a guest may join, for [`LOGIN`] `methods`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Methods {
    pub server: PeerInfo,
    pub oidc: bool,
    pub pairing: bool,
}

/// The first line of [`LOGIN`] `oidc`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LoginPrompt {
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub user_code: String,
    pub expires_in: u64,
}

/// A device in [`ACCOUNT`] `info`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceInfo {
    pub name: String,
    pub fingerprint: String,
    pub added: u64,
    /// The key that asked.
    pub this: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    pub account: AccountInfo,
    pub devices: Vec<DeviceInfo>,
    pub server: PeerInfo,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Invite {
    pub code: String,
    pub expires_in: u64,
}

/// `login` in `server.json`: how people log in to a server for several
/// people.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LoginConfig {
    /// Single sign-on with OpenID Connect's device flow.
    pub oidc: Option<crate::oidc::Provider>,
    /// Make an account for a sign-on identity the server has not seen.
    /// Off: only identities an administrator added log in.
    pub signup: bool,
    /// With `signup`: verified emails of these domains get an account. `*`
    /// lets in everyone the provider knows, which is only right for a
    /// provider of your own. Without a domain or an email nobody signs up.
    pub allowed_domains: Vec<String>,
    /// With `signup`: these verified emails get an account.
    pub allowed_emails: Vec<String>,
}

impl LoginConfig {
    /// Whether `claims` may get a new account.
    pub fn may_sign_up(&self, claims: &crate::oidc::Claims) -> bool {
        if !self.signup {
            return false;
        }
        if self.allowed_domains.iter().any(|d| d == "*") {
            return true;
        }
        let Some(email) = claims.email.as_deref().filter(|_| claims.email_verified) else {
            return false;
        };
        let email = email.to_ascii_lowercase();
        (self.allowed_emails.iter()).any(|e| e.eq_ignore_ascii_case(&email))
            || (self.allowed_domains.iter()).any(|d| {
                email
                    .rsplit_once('@')
                    .is_some_and(|(_, host)| host.eq_ignore_ascii_case(d))
            })
    }
}

/// Something that changed here, for the app that serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A device joined; on a desktop, the machine book changed too.
    Joined { name: String },
    /// The project list of an account changed.
    Projects,
}

pub type OnChange = Arc<dyn Fn(Change) + Send + Sync>;

/// Serializes changes to `accounts.json` and the book in this process, by
/// the server and by the client's side alike.
static FILES: Mutex<()> = Mutex::new(());

/// A started pairing waiting for its `finish`.
struct Pending {
    state: pairing::ServerPake,
    code: String,
    account: String,
    client: String,
    device: PeerInfo,
    at: Instant,
}

/// What the channels need of the server.
#[derive(Clone)]
pub struct Context {
    pub paths: Paths,
    pub server_key: PublicKey,
    /// A desktop serving from the app: one person, the owner.
    pub personal: bool,
    pub login: LoginConfig,
    /// Addresses the app says this machine answers on.
    pub advertise: Vec<String>,
    pub on_change: Option<OnChange>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
}

impl Context {
    pub fn new(paths: Paths, server_key: PublicKey) -> Self {
        Self {
            paths,
            server_key,
            personal: false,
            login: LoginConfig::default(),
            advertise: Vec::new(),
            on_change: None,
            pending: Arc::default(),
        }
    }

    /// Whether unknown keys may log in as guests: a code waits, or single
    /// sign-on is on.
    pub fn accepts_guests(&self) -> bool {
        self.login.oidc.is_some()
            || !CodeStore::new(self.paths.pairing_codes())
                .active()
                .is_empty()
    }

    /// This server as it describes itself.
    pub fn peer_info(&self) -> PeerInfo {
        let book = Book::load(&self.paths.book());
        PeerInfo {
            name: book.this_name(),
            kind: if self.personal {
                Kind::Desktop
            } else {
                Kind::Server
            },
            addresses: self.advertise.clone(),
            owner: if self.personal {
                book.owner.clone()
            } else {
                String::new()
            },
        }
    }

    fn changed(&self, change: Change) {
        if let Some(on_change) = &self.on_change {
            on_change(change);
        }
    }

    /// Makes a pairing code for `account`, which must exist; on a desktop
    /// for the owner, whose account is made on the first code.
    pub fn invite(&self, account: &str, label: Option<&str>) -> Result<Invite, String> {
        let _files = FILES.lock().unwrap();
        let path = self.paths.accounts();
        let mut accounts = Accounts::load(&path).map_err(|e| e.to_string())?;
        if account == accounts::OWNER && accounts.get(accounts::OWNER).is_none() {
            let owner = Book::load(&self.paths.book()).owner;
            accounts.ensure(accounts::OWNER, &owner);
            accounts.save(&path).map_err(|e| e.to_string())?;
        }
        if accounts.get(account).is_none() {
            return Err(format!("no account {account}"));
        }
        let code = CodeStore::new(self.paths.pairing_codes())
            .create(account, label, CODE_LIFETIME)
            .map_err(|e| e.to_string())?;
        Ok(Invite {
            code: code.to_string(),
            expires_in: CODE_LIFETIME.as_secs(),
        })
    }

    /// The first half of a pairing: answers the client's SPAKE2 message.
    fn pair_start(&self, client: &PublicKey, start: PairStart) -> Result<PairReply, String> {
        let store = CodeStore::new(self.paths.pairing_codes());
        let id = start.id.to_ascii_uppercase();
        // Taking the attempt before answering counts a wrong guess even
        // when the client hangs up after the server's confirmation told it.
        let entry = (store.attempt(&id).map_err(|e| e.to_string())?)
            .ok_or("no pairing code waits with this id, or it expired")?;
        let msg_a = STANDARD.decode(&start.msg).map_err(|_| "bad message")?;
        let (state, msg_b, confirm) = pairing::server_respond(
            &entry.secret,
            &client.fingerprint(),
            &self.server_key.fingerprint(),
            &msg_a,
        )
        .map_err(|e| e.to_string())?;
        let ticket = random_ticket()?;
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|_, p| p.at.elapsed() < PENDING_FOR);
        if pending.len() >= 64 {
            return Err("too many pairings at once; try again in a minute".into());
        }
        pending.insert(
            ticket.clone(),
            Pending {
                state,
                code: id,
                account: entry.account.clone(),
                client: client.fingerprint(),
                device: start.device,
                at: Instant::now(),
            },
        );
        Ok(PairReply {
            msg: STANDARD.encode(msg_b),
            confirm: STANDARD.encode(confirm),
            ticket,
        })
    }

    /// The second half: checks the client's confirmation and adds its key.
    fn pair_finish(&self, client: &PublicKey, finish: PairFinish) -> Result<Joined, String> {
        let pending = self.pending.lock().unwrap().remove(&finish.ticket);
        let Some(pending) = pending.filter(|p| p.at.elapsed() < PENDING_FOR) else {
            return Err("this pairing took too long; start again".into());
        };
        if pending.client != client.fingerprint() {
            return Err("this pairing was started by another key".into());
        }
        let store = CodeStore::new(self.paths.pairing_codes());
        let confirm = STANDARD
            .decode(&finish.confirm)
            .map_err(|_| "bad confirmation")?;
        if pairing::server_finish(pending.state, &confirm).is_err() {
            return Err("wrong code".into());
        }
        let _ = store.consume(&pending.code);
        self.join(client, &pending.account, pending.device)
    }

    /// Adds `client` as a device of `account`, and on a desktop lists a
    /// desktop client in the machine book.
    fn join(&self, client: &PublicKey, account: &str, device: PeerInfo) -> Result<Joined, String> {
        let device_name = book::clean_name(&device.name);
        let _files = FILES.lock().unwrap();
        let path = self.paths.accounts();
        let mut accounts = Accounts::load(&path).map_err(|e| e.to_string())?;
        if !accounts.add_device(account, client, &device_name) {
            return Err(format!("the account {account} is gone"));
        }
        accounts.save(&path).map_err(|e| e.to_string())?;
        let info = accounts
            .get(account)
            .map(|a| AccountInfo {
                id: a.id.clone(),
                name: a.name.clone(),
            })
            .unwrap_or_default();
        let mut machines = Vec::new();
        if self.personal {
            let book_path = self.paths.book();
            let mut book = Book::load(&book_path);
            if book.owner.is_empty() && !device.owner.is_empty() {
                book.owner = accounts::clean_name(&device.owner);
            }
            if device.kind == Kind::Desktop {
                book.upsert(Machine {
                    name: device_name.clone(),
                    kind: Kind::Desktop,
                    key: client.to_line(&device_name),
                    addresses: device
                        .addresses
                        .iter()
                        .map(|a| book::with_port(a))
                        .collect(),
                    account: None,
                    projects: true,
                    added: accounts::now(),
                });
                for address in &device.addresses {
                    trust(&self.paths, address, client, false).map_err(|e| e.to_string())?;
                }
            }
            book.save(&book_path).map_err(|e| e.to_string())?;
            machines = (book.machines.iter())
                .filter(|m| m.kind == Kind::Desktop && m.public_key().as_ref() != Some(client))
                .cloned()
                .collect();
        }
        drop(_files);
        self.changed(Change::Joined { name: device_name });
        Ok(Joined {
            account: info,
            server: self.peer_info(),
            machines,
        })
    }

    /// Joins `client` to the account of a single sign-on identity.
    fn oidc_join(
        &self,
        client: &PublicKey,
        claims: &crate::oidc::Claims,
        device: PeerInfo,
    ) -> Result<Joined, String> {
        let account = {
            let _files = FILES.lock().unwrap();
            let path = self.paths.accounts();
            let mut accounts = Accounts::load(&path).map_err(|e| e.to_string())?;
            let id = match accounts.of_login(&claims.issuer, &claims.subject) {
                Some(account) => account.id.clone(),
                None if self.login.may_sign_up(claims) => {
                    let name = (claims.name.clone())
                        .or_else(|| claims.preferred_username.clone())
                        .or_else(|| claims.email.clone())
                        .unwrap_or_else(|| claims.subject.clone());
                    accounts.ensure_login(
                        &claims.issuer,
                        &claims.subject,
                        &accounts::clean_name(&name),
                    )
                }
                None => {
                    return Err("this server has no account for you; ask its administrator".into());
                }
            };
            accounts.save(&path).map_err(|e| e.to_string())?;
            id
        };
        self.join(client, &account, device)
    }

    fn info(&self, client: &PublicKey) -> Result<Info, String> {
        let accounts = Accounts::load(&self.paths.accounts()).map_err(|e| e.to_string())?;
        let account = accounts
            .of_key(client)
            .ok_or("this key belongs to no account here")?;
        Ok(Info {
            account: AccountInfo {
                id: account.id.clone(),
                name: account.name.clone(),
            },
            devices: (account.devices.iter())
                .map(|d| DeviceInfo {
                    name: d.name.clone(),
                    fingerprint: d.public_key().map(|k| k.fingerprint()).unwrap_or_default(),
                    added: d.added,
                    this: d.public_key().as_ref() == Some(client),
                })
                .collect(),
            server: self.peer_info(),
        })
    }

    fn remove_device(&self, client: &PublicKey, fingerprint: &str) -> Result<bool, String> {
        let _files = FILES.lock().unwrap();
        let path = self.paths.accounts();
        let mut accounts = Accounts::load(&path).map_err(|e| e.to_string())?;
        let account = accounts
            .of_key(client)
            .ok_or("this key belongs to no account here")?;
        let Some(key) = (account.devices.iter())
            .filter_map(|d| d.public_key())
            .find(|k| k.fingerprint() == fingerprint)
        else {
            return Ok(false);
        };
        accounts.remove_device(&key);
        accounts.save(&path).map_err(|e| e.to_string())?;
        if self.personal {
            let mut book = Book::load(&self.paths.book());
            if let Some(name) = book.by_key(&key).map(|m| m.name.clone()) {
                book.forget(&name);
                book.save(&self.paths.book()).map_err(|e| e.to_string())?;
            }
        }
        Ok(true)
    }

    /// Answers a [`PAIR`] open.
    pub fn open_pair(
        &self,
        id: u32,
        args: Vec<String>,
        client: PublicKey,
        out: Outbox,
    ) -> Box<dyn Channel> {
        let context = self.clone();
        answer(id, out, move |input| {
            match args.first().map(String::as_str) {
                Some("start") => to_json(&context.pair_start(&client, from_json(&input)?)?),
                Some("finish") => to_json(&context.pair_finish(&client, from_json(&input)?)?),
                _ => Err("usage: start | finish".into()),
            }
        })
    }

    /// Answers a [`LOGIN`] open.
    pub fn open_login(
        &self,
        id: u32,
        args: Vec<String>,
        client: PublicKey,
        out: Outbox,
    ) -> Box<dyn Channel> {
        let context = self.clone();
        match args.first().map(String::as_str) {
            Some("methods") => answer(id, out, move |_| {
                to_json(&Methods {
                    server: context.peer_info(),
                    oidc: context.login.oidc.is_some(),
                    pairing: !CodeStore::new(context.paths.pairing_codes())
                        .active()
                        .is_empty(),
                })
            }),
            Some("oidc") => Box::new(OidcLogin {
                id,
                context,
                client,
                input: Vec::new(),
                out: Some(out),
                cancel: Arc::new(AtomicBool::new(false)),
            }),
            _ => answer(id, out, |_| Err("usage: methods | oidc".into())),
        }
    }

    /// Answers an [`ACCOUNT`] open from a device of an account. A key that
    /// `authorized_keys` limits to VMs (`vm_only`) makes no codes for an
    /// account with more access than it has itself.
    pub fn open_account(
        &self,
        id: u32,
        args: Vec<String>,
        client: PublicKey,
        vm_only: bool,
        out: Outbox,
    ) -> Box<dyn Channel> {
        let context = self.clone();
        answer(id, out, move |_| match args.first().map(String::as_str) {
            Some("info") => to_json(&context.info(&client)?),
            Some("machines") => {
                context.info(&client)?;
                if !context.personal {
                    return to_json(&MachineList::default());
                }
                let book = Book::load(&context.paths.book());
                to_json(&MachineList {
                    machines: (book.machines.iter())
                        .filter(|m| {
                            m.kind == Kind::Desktop && m.public_key().as_ref() != Some(&client)
                        })
                        .cloned()
                        .collect(),
                    removed: book.removed,
                })
            }
            Some("invite") => {
                let account = context.info(&client)?.account.id;
                let accounts =
                    Accounts::load(&context.paths.accounts()).map_err(|e| e.to_string())?;
                if vm_only && accounts.get(&account).is_none_or(|a| a.host != Some(false)) {
                    return Err("this key is limited to VMs, so it lets no other device in".into());
                }
                to_json(&context.invite(&account, args.get(1).map(String::as_str))?)
            }
            Some("remove-device") => {
                let fingerprint = args.get(1).ok_or("usage: remove-device FINGERPRINT")?;
                to_json(&context.remove_device(&client, fingerprint)?)
            }
            _ => Err("usage: info | machines | invite [LABEL] | remove-device FINGERPRINT".into()),
        })
    }
}

fn random_ticket() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn from_json<T: serde::de::DeserializeOwned>(input: &[u8]) -> Result<T, String> {
    serde_json::from_slice(input).map_err(|e| format!("bad request: {e}"))
}

fn to_json<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    serde_json::to_vec(value).map_err(|e| e.to_string())
}

/// A channel that reads its whole input and answers once.
pub(crate) fn answer(
    id: u32,
    out: Outbox,
    respond: impl FnOnce(Vec<u8>) -> Result<Vec<u8>, String> + Send + 'static,
) -> Box<dyn Channel> {
    Box::new(Answer {
        id,
        input: Vec::new(),
        out: Some(out),
        respond: Some(Box::new(respond)),
    })
}

type Respond = Box<dyn FnOnce(Vec<u8>) -> Result<Vec<u8>, String> + Send>;

struct Answer {
    id: u32,
    input: Vec<u8>,
    out: Option<Outbox>,
    respond: Option<Respond>,
}

impl Channel for Answer {
    fn input(&mut self, data: Vec<u8>) {
        if self.input.len() + data.len() <= MAX_INPUT {
            self.input.extend_from_slice(&data);
        }
    }

    fn close_input(&mut self) {
        let (Some(out), Some(respond)) = (self.out.take(), self.respond.take()) else {
            return;
        };
        send_result(self.id, &out, respond(std::mem::take(&mut self.input)));
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        self.out = None;
    }
}

fn send_result(id: u32, out: &Outbox, result: Result<Vec<u8>, String>) {
    match result {
        Ok(data) => {
            let _ = out.send(Msg::Data(id, data));
            let _ = out.send(Msg::Exit(id, 0));
        }
        Err(error) => {
            let _ = out.send(Msg::Stderr(id, format!("{error}\n").into_bytes()));
            let _ = out.send(Msg::Exit(id, 1));
        }
    }
}

/// [`LOGIN`] `oidc`: input is the device's [`PeerInfo`]; output is a
/// [`LoginPrompt`] line, then a [`Joined`] line once the person logged in.
struct OidcLogin {
    id: u32,
    context: Context,
    client: PublicKey,
    input: Vec<u8>,
    out: Option<Outbox>,
    cancel: Arc<AtomicBool>,
}

impl Channel for OidcLogin {
    fn input(&mut self, data: Vec<u8>) {
        if self.input.len() + data.len() <= MAX_INPUT {
            self.input.extend_from_slice(&data);
        }
    }

    fn close_input(&mut self) {
        let Some(out) = self.out.take() else {
            return;
        };
        let (id, context, client, cancel) = (
            self.id,
            self.context.clone(),
            self.client.clone(),
            self.cancel.clone(),
        );
        let input = std::mem::take(&mut self.input);
        std::thread::spawn(move || {
            let result = (|| {
                let device: PeerInfo = from_json(&input)?;
                let provider = context
                    .login
                    .oidc
                    .clone()
                    .ok_or("this server offers no single sign-on")?;
                let discovery = crate::oidc::discover(&provider).map_err(|e| e.to_string())?;
                let start = crate::oidc::start(&provider, &discovery).map_err(|e| e.to_string())?;
                let mut line = to_json(&LoginPrompt {
                    verification_uri: start.verification_uri.clone(),
                    verification_uri_complete: start.verification_uri_complete.clone(),
                    user_code: start.user_code.clone(),
                    expires_in: start.expires_in.as_secs(),
                })?;
                line.push(b'\n');
                let _ = out.send(Msg::Data(id, line));
                let claims = crate::oidc::wait(&provider, &discovery, &start, &cancel)
                    .map_err(|e| e.to_string())?;
                let mut joined = to_json(&context.oidc_join(&client, &claims, device)?)?;
                joined.push(b'\n');
                Ok(joined)
            })();
            send_result(id, &out, result);
        });
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn kill(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.out = None;
    }
}

// --- the client's side ------------------------------------------------------

/// How this machine describes itself to a machine it pairs with or logs in
/// to: its name, that it is a desktop, the addresses it serves on, and the
/// person's name.
pub fn me(paths: &Paths, addresses: Vec<String>) -> PeerInfo {
    let book = Book::load(&paths.book());
    PeerInfo {
        name: book.this_name(),
        kind: Kind::Desktop,
        addresses,
        owner: book.owner,
    }
}

/// Pairs this machine with the machine at `address` using a code shown
/// there. On success the machine is in the book under the name it gave,
/// trusted on `address` and its own addresses; a desktop may also connect
/// back, as the owner's, when `own` says it is this person's computer. The
/// other side alone must not decide that: a server could call itself a
/// desktop and get a shell here. Returns the name it got here and what it
/// said.
pub fn pair(
    paths: &Paths,
    address: &str,
    code: &str,
    device: PeerInfo,
    own: bool,
) -> io::Result<(String, Joined)> {
    let code = pairing::parse_code(code).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "a pairing code has 12 letters and digits, like AB-CDEFG-HJKMN",
        )
    })?;
    let address = book::with_port(address);
    let (mut session, server_key) = crate::client::connect_untrusted(paths, &address)?;
    let identity = paths.load_identity()?;
    let (state, msg_a) = pairing::client_start(
        &code.secret,
        &identity.public().fingerprint(),
        &server_key.fingerprint(),
    );
    let start = PairStart {
        id: code.id.clone(),
        msg: STANDARD.encode(msg_a),
        device,
    };
    let reply: PairReply = call_json(
        &mut session,
        1,
        PAIR,
        &["start"],
        &to_json(&start).map_err(io::Error::other)?,
    )?;
    let msg_b = STANDARD
        .decode(&reply.msg)
        .map_err(|_| io::Error::other("bad answer"))?;
    let server_confirm = STANDARD
        .decode(&reply.confirm)
        .map_err(|_| io::Error::other("bad answer"))?;
    let confirm = pairing::client_finish(state, &msg_b, &server_confirm).map_err(|_| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "wrong code, or someone in between: check the code on the other machine and try again",
        )
    })?;
    let finish = PairFinish {
        ticket: reply.ticket,
        confirm: STANDARD.encode(confirm),
    };
    let joined: Joined = call_json(
        &mut session,
        2,
        PAIR,
        &["finish"],
        &to_json(&finish).map_err(io::Error::other)?,
    )?;
    let name = remember(paths, &address, &server_key, &joined, own)?;
    Ok((name, joined))
}

/// How the machine at `address` lets new devices in. Its key must be
/// trusted already.
pub fn methods(paths: &Paths, address: &str) -> io::Result<Methods> {
    let mut session = crate::client::connect(paths, address)?;
    call_json(&mut session, 1, LOGIN, &["methods"], b"")
}

/// Logs in to the server at `address` with single sign-on. `on_prompt`
/// gets where to log in, and should open it in a browser; this returns once
/// the person logged in there, or the login failed or expired. The
/// server's key must be trusted already.
pub fn login(
    paths: &Paths,
    address: &str,
    device: PeerInfo,
    mut on_prompt: impl FnMut(&LoginPrompt),
) -> io::Result<(String, Joined)> {
    let address = book::with_port(address);
    let mut session = crate::client::connect(paths, &address)?;
    let server_key = session.peer.clone();
    let mut prompted = false;
    let output = crate::client::exchange(
        &mut session,
        1,
        LOGIN,
        &["oidc"],
        &to_json(&device).map_err(io::Error::other)?,
        |line| {
            if !prompted && let Ok(prompt) = serde_json::from_slice::<LoginPrompt>(line) {
                prompted = true;
                on_prompt(&prompt);
            }
        },
    )?;
    if output.code != 0 {
        return Err(failure(&output));
    }
    let last = output
        .stdout
        .split(|b| *b == b'\n')
        .rfind(|l| !l.is_empty())
        .unwrap_or(&[]);
    let joined: Joined =
        serde_json::from_slice(last).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let name = remember(paths, &address, &server_key, &joined, false)?;
    Ok((name, joined))
}

/// Asks the desktop `name` for the owner's other desktops, adds the ones
/// this machine does not know yet and drops the ones removed there since
/// they were paired. Returns whether the book changed.
pub fn sync_machines(paths: &Paths, name: &str) -> io::Result<bool> {
    let mut session = crate::client::connect(paths, name)?;
    let list: MachineList = call_json(&mut session, 1, ACCOUNT, &["machines"], b"")?;
    apply_list(paths, list)
}

fn apply_list(paths: &Paths, list: MachineList) -> io::Result<bool> {
    let own = paths.load_identity()?.public().clone();
    let _files = FILES.lock().unwrap();
    let mut book = Book::load(&paths.book());
    let mut accounts = Accounts::load(&paths.accounts())?;
    let mut changed = false;
    for removed in list.removed {
        let Some(key) = PublicKey::parse(&removed.key).filter(|key| *key != own) else {
            continue;
        };
        if book.removed_at(&key).is_some_and(|at| at >= removed.at) {
            continue;
        }
        if let Some(machine) = book.by_key(&key).cloned() {
            if machine.kind != Kind::Desktop || machine.added >= removed.at {
                continue;
            }
            drop_machine(paths, &mut book, &mut accounts, &machine)?;
        }
        book.note_removed(&key, removed.at);
        changed = true;
    }
    for machine in list.machines {
        let Some(key) = machine.public_key().filter(|key| *key != own) else {
            continue;
        };
        if machine.kind != Kind::Desktop
            || book.by_key(&key).is_some()
            || book.removed_at(&key).is_some_and(|at| at >= machine.added)
        {
            continue;
        }
        own_desktop(paths, &mut book, &mut accounts, &key, machine)?;
        changed = true;
    }
    if changed {
        accounts.save(&paths.accounts())?;
        book.save(&paths.book())?;
    }
    Ok(changed)
}

/// Removes the machine `name` from the book, its key from the owner's
/// devices and its lines from `known_hosts`. The owner's other desktops
/// drop a removed desktop too when they sync. Returns the machine.
pub fn forget_machine(paths: &Paths, name: &str) -> io::Result<Option<Machine>> {
    let _files = FILES.lock().unwrap();
    let mut book = Book::load(&paths.book());
    let mut accounts = Accounts::load(&paths.accounts())?;
    let Some(machine) = book.forget(name) else {
        return Ok(None);
    };
    drop_machine(paths, &mut book, &mut accounts, &machine)?;
    accounts.save(&paths.accounts())?;
    book.save(&paths.book())?;
    Ok(Some(machine))
}

/// Takes `machine` out of the book, the accounts and `known_hosts`.
fn drop_machine(
    paths: &Paths,
    book: &mut Book,
    accounts: &mut Accounts,
    machine: &Machine,
) -> io::Result<()> {
    book.remove(&machine.name);
    let Some(key) = machine.public_key() else {
        return Ok(());
    };
    accounts.remove_device(&key);
    for address in &machine.addresses {
        let address = book::with_port(address);
        if keys::host_trust(&paths.known_hosts(), &address, &key)? == HostTrust::Trusted {
            keys::forget_host(&paths.known_hosts(), &address)?;
        }
    }
    Ok(())
}

/// Asks the machine `name` for this device's account there.
pub fn account_info(paths: &Paths, name: &str) -> io::Result<Info> {
    let mut session = crate::client::connect(paths, name)?;
    call_json(&mut session, 1, ACCOUNT, &["info"], b"")
}

/// Asks the machine `name` for a pairing code for another device of this
/// device's account there.
pub fn remote_invite(paths: &Paths, name: &str) -> io::Result<Invite> {
    let mut session = crate::client::connect(paths, name)?;
    call_json(&mut session, 1, ACCOUNT, &["invite"], b"")
}

/// Records a machine this one joined: in the book, in `known_hosts`, and
/// for a desktop of this person (`own`), as the owner's so it may connect
/// back.
fn remember(
    paths: &Paths,
    address: &str,
    key: &PublicKey,
    joined: &Joined,
    own: bool,
) -> io::Result<String> {
    let own = own && joined.server.kind == Kind::Desktop;
    let own_key = paths.load_identity()?.public().clone();
    let _files = FILES.lock().unwrap();
    let mut book = Book::load(&paths.book());
    let mut accounts = Accounts::load(&paths.accounts())?;
    // The pairing or login just proved the key on this address, so an older
    // one there is out of date.
    trust(paths, address, key, true)?;
    let mut addresses = vec![address.to_owned()];
    // Only the person's own desktop may say where else it is: a server
    // could name addresses of other machines.
    if own {
        for other in &joined.server.addresses {
            let other = book::with_port(other);
            if !addresses.contains(&other) {
                addresses.push(other);
            }
        }
    }
    let host = address.rsplit_once(':').map_or(address, |(h, _)| h);
    let machine = Machine {
        name: if joined.server.name.is_empty() {
            host.to_owned()
        } else {
            joined.server.name.clone()
        },
        kind: if own { Kind::Desktop } else { Kind::Server },
        key: key.to_line(""),
        addresses,
        account: (!own).then(|| accounts::clean_name(&joined.account.name)),
        projects: true,
        added: accounts::now(),
    };
    let name = if own {
        if book.owner.is_empty() {
            book.owner = accounts::clean_name(&joined.server.owner);
        }
        let name = own_desktop(paths, &mut book, &mut accounts, key, machine)?;
        for other in &joined.machines {
            if let Some(other_key) = other.public_key()
                && other_key != own_key
                && book.by_key(&other_key).is_none()
                && (book.removed_at(&other_key)).is_none_or(|at| at < other.added)
            {
                own_desktop(paths, &mut book, &mut accounts, &other_key, other.clone())?;
            }
        }
        accounts.save(&paths.accounts())?;
        name
    } else {
        // What was this person's desktop and is joined as a server now loses
        // its access here.
        if accounts.remove_device(key) {
            accounts.save(&paths.accounts())?;
        }
        book.upsert(machine)
    };
    book.save(&paths.book())?;
    Ok(name)
}

/// Trusts `key` on `address`. Another key trusted there goes only when
/// `replace` says so.
fn trust(paths: &Paths, address: &str, key: &PublicKey, replace: bool) -> io::Result<()> {
    let path = paths.known_hosts();
    let address = book::with_port(address);
    match keys::host_trust(&path, &address, key)? {
        HostTrust::Trusted => return Ok(()),
        HostTrust::Changed if !replace => return Ok(()),
        HostTrust::Changed => keys::forget_host(&path, &address)?,
        HostTrust::Unknown => {}
    }
    keys::trust_host(&path, &address, key)
}

/// Adds a desktop of the owner: in the book, trusted on its addresses, and
/// let in as the owner's device.
fn own_desktop(
    paths: &Paths,
    book: &mut Book,
    accounts: &mut Accounts,
    key: &PublicKey,
    machine: Machine,
) -> io::Result<String> {
    for address in &machine.addresses {
        trust(paths, address, key, false)?;
    }
    let name = book.upsert(Machine {
        kind: Kind::Desktop,
        account: None,
        projects: true,
        ..machine
    });
    accounts.ensure(accounts::OWNER, &book.owner);
    accounts.add_device(accounts::OWNER, key, &name);
    Ok(name)
}

fn call_json<T: serde::de::DeserializeOwned>(
    session: &mut crate::handshake::Session<std::net::TcpStream>,
    id: u32,
    program: &str,
    args: &[&str],
    input: &[u8],
) -> io::Result<T> {
    let output = crate::client::exchange(session, id, program, args, input, |_| {})?;
    if output.code != 0 {
        return Err(failure(&output));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn failure(output: &crate::client::CallOutput) -> io::Error {
    let text = String::from_utf8_lossy(&output.stderr);
    let text = crate::sanitize_terminal_text(text.trim());
    let kind = if text.contains("wrong code")
        || text.contains("not allowed")
        || text.contains("no account")
    {
        io::ErrorKind::PermissionDenied
    } else {
        io::ErrorKind::Other
    };
    io::Error::new(
        kind,
        if text.is_empty() {
            "the machine refused".to_owned()
        } else {
            text
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_up_follows_the_allow_lists() {
        let claims = |email: &str, verified| crate::oidc::Claims {
            issuer: "i".into(),
            subject: "s".into(),
            email: Some(email.into()),
            email_verified: verified,
            name: None,
            preferred_username: None,
        };
        let mut config = LoginConfig::default();
        assert!(!config.may_sign_up(&claims("a@x.org", true)));
        config.signup = true;
        assert!(
            !config.may_sign_up(&claims("a@x.org", true)),
            "no list lets nobody in"
        );
        config.allowed_domains = vec!["*".into()];
        assert!(config.may_sign_up(&claims("a@x.org", false)));
        config.allowed_domains = vec!["x.org".into()];
        assert!(config.may_sign_up(&claims("A@X.org", true)));
        assert!(!config.may_sign_up(&claims("a@x.org", false)));
        assert!(!config.may_sign_up(&claims("a@y.org", true)));
        config.allowed_emails = vec!["b@y.org".into()];
        assert!(config.may_sign_up(&claims("b@y.org", true)));
    }
}
