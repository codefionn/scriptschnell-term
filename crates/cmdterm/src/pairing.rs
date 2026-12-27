//! The Remote machines page's actions: the person's and this machine's
//! names, the machines of the book (`cmdterm_remote::book`), pairing with a
//! code another machine shows, single sign-on on a server, SSH hosts, and
//! the pairing code this machine shows another device.
//!
//! Pairing and logging in talk to another machine, so they run on threads
//! that keep their progress in [`Shared`]; [`Workspace::poll_pairing`] reads
//! it on the UI thread. Everything else reads and writes small local files
//! on the UI thread.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use cmdterm_env::RemoteTarget;
use cmdterm_remote::book::{self, Kind, Machine};
use cmdterm_remote::keys::{self, HostTrust};
use cmdterm_remote::{accounts, enroll};
use schnellui::RedrawSignal;

use crate::machines::{MachineText, Probe, Shared, Trouble};
use crate::workspace::Workspace;

/// A text field of the Remote machines page that [`MachineText`] does not
/// hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairText {
    Owner,
    ThisName,
    Code,
    Ssh,
}

/// What pairing or single sign-on is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PairJob {
    #[default]
    Idle,
    /// Pairing with the machine at this address.
    Pairing(String),
    Paired(String),
    /// Fetching the key of the server at this address, or asking it for
    /// single sign-on.
    Asking(String),
    /// The server's key is not trusted yet: the probe shows it, and
    /// trusting it goes on with the login.
    TrustFirst(String),
    /// Waiting for the person to log in on the page at `url`.
    Prompt {
        url: String,
        code: String,
    },
    LoggedIn {
        name: String,
        account: String,
    },
    /// What went wrong, in the app's words.
    Failed(String),
}

impl PairJob {
    /// A thread talks to another machine.
    pub fn busy(&self) -> bool {
        matches!(
            self,
            PairJob::Pairing(_) | PairJob::Asking(_) | PairJob::Prompt { .. }
        )
    }
}

/// A pairing code this machine shows another device.
#[derive(Clone, Debug)]
pub struct ShownCode {
    pub code: String,
    /// The part of the code the server finds it by, to cancel it.
    pub id: String,
}

/// The Remote machines page's own state.
#[derive(Default)]
pub struct PairingUi {
    pub job: Shared<PairJob>,
    /// Bumped when a job is cancelled or a new one starts: a thread whose
    /// number is no longer current drops its result.
    generation: Arc<AtomicU64>,
    /// What was typed into the name fields since they were saved. `None`
    /// shows the book's.
    pub owner: Option<String>,
    pub this_name: Option<String>,
    pub code: String,
    pub ssh: String,
    pub ssh_error: Option<String>,
    /// The field typed in last, which keeps focus through a rebuild. `None`
    /// is the address field.
    pub typing: Option<PairText>,
    pub shown: Option<ShownCode>,
    pub code_error: Option<String>,
    /// Whether the Advanced part of the page is open.
    pub advanced: bool,
}

impl PairingUi {
    /// Sets the job of the thread started at `generation`, unless it was
    /// cancelled.
    fn set_if(job: &Shared<PairJob>, generation: &AtomicU64, started: u64, value: PairJob) {
        if generation.load(Ordering::Acquire) == started {
            job.set(value);
        }
    }
}

fn wake_up(wake: &Arc<OnceLock<RedrawSignal>>) {
    if let Some(signal) = wake.get() {
        signal.request_redraw();
    }
}

/// An error of the remote client in the page's words: without the OS error
/// code, and as the app words a reason it knows.
fn reason(tr: &'static crate::i18n::Strings, error: &str) -> String {
    let error = crate::machines::without_os_error(error.trim());
    Trouble::of(error).map_or_else(|| error.to_owned(), |trouble| trouble.short(tr))
}

/// The machine name an SSH destination gets: its host, without user and
/// port.
pub(crate) fn ssh_name(destination: &str) -> String {
    let host = destination.rsplit_once('@').map_or(destination, |(_, h)| h);
    let host = host.split(':').next().unwrap_or(host);
    book::clean_name(host)
}

impl Workspace {
    /// The addresses other machines reach this one on, for the machines it
    /// pairs with: none while it does not serve.
    pub fn pairing_addresses(&self) -> Vec<String> {
        let inner = self.borrow();
        let Some(serving) = inner.serving.as_ref() else {
            return Vec::new();
        };
        let vpn: Vec<std::net::IpAddr> = (inner.settings_ui.machines.vpn.get().networks.iter())
            .filter_map(|network| network.this.as_ref())
            .flat_map(|peer| peer.ips.iter().copied())
            .collect();
        crate::served::reachable_addresses(serving.bound, &vpn)
    }

    /// Mirrors one of the page's own fields. The field keeps its text, so
    /// the page rebuilds only when another control gives up focus to it.
    pub fn set_pair_text(&self, field: PairText, value: &str) {
        let mut inner = self.borrow_mut();
        inner.release_settings_focus();
        let ui = &mut inner.settings_ui.machines;
        let pairing = &mut ui.pairing;
        match field {
            PairText::Owner => pairing.owner = Some(value.to_owned()),
            PairText::ThisName => pairing.this_name = Some(value.to_owned()),
            PairText::Code => pairing.code = value.to_owned(),
            PairText::Ssh => pairing.ssh = value.to_owned(),
        }
        pairing.typing = Some(field);
        // The settings keep focus in a field typed in through a rebuild.
        ui.form.typing_address = true;
    }

    /// The address field under Add a machine: [`MachineText::Address`],
    /// which the key probe also reads.
    pub fn set_pair_address(&self, value: &str) {
        self.borrow_mut().settings_ui.machines.pairing.typing = None;
        self.set_machine_text(MachineText::Address, value);
    }

    /// Saves the person's name typed into Your name.
    pub fn save_owner(&self) {
        let Some(owner) = self.borrow_mut().settings_ui.machines.pairing.owner.take() else {
            return;
        };
        self.edit_book(|book| {
            book.owner = owner.trim().to_owned();
            Ok(())
        });
    }

    /// Saves the name typed into This machine's name. An empty field goes
    /// back to the host name.
    pub fn save_this_name(&self) {
        let Some(typed) = self
            .borrow_mut()
            .settings_ui
            .machines
            .pairing
            .this_name
            .take()
        else {
            return;
        };
        let tr = self.tr();
        let name = book::clean_name(&typed);
        if name.is_empty() && !typed.trim().is_empty() {
            self.toast_failed(tr.name_invalid);
            return;
        }
        self.edit_book(|book| {
            book.name = name;
            Ok(())
        });
    }

    /// Changes the book and saves it, then reads the page's files again.
    fn edit_book(&self, change: impl FnOnce(&mut book::Book) -> Result<(), String>) -> bool {
        let tr = self.tr();
        let path = self.remote_paths().book();
        let mut book = book::Book::load(&path);
        let saved = change(&mut book).and_then(|()| book.save(&path).map_err(|e| e.to_string()));
        let ok = match saved {
            Ok(()) => {
                self.toast_done(tr.toast_saved);
                true
            }
            Err(error) => {
                self.toast_failed((tr.config_not_saved)(&error));
                false
            }
        };
        self.refresh_machines();
        ok
    }

    /// The switch on a machine's row: shows its projects in the sidebar.
    pub fn set_machine_projects(&self, name: &str, on: bool) {
        let saved = self.edit_book(|book| {
            let machine = (book.machines.iter_mut())
                .find(|m| m.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("no machine is called {name}"))?;
            machine.projects = on;
            Ok(())
        });
        if saved {
            self.refresh_fused_machines();
        }
    }

    /// Remove on a machine's row: the first click asks, the second
    /// removes it.
    pub fn remove_machine_clicked(&self, name: &str) {
        let armed = format!("book:{name}");
        let confirmed = {
            let mut inner = self.borrow_mut();
            let ui = &mut inner.settings_ui.machines;
            let confirmed = ui.forget_armed.as_deref() == Some(armed.as_str());
            ui.forget_armed = (!confirmed).then_some(armed);
            inner.dirty.settings = true;
            confirmed
        };
        if confirmed {
            self.remove_machine(name);
        }
    }

    /// Takes the machine `name` out of the book and its projects out of
    /// the sidebar. [`enroll::forget_machine`] also drops its key from
    /// `known_hosts` and, for a desktop, its device here, and the owner's
    /// other desktops drop it on their next sync.
    pub fn remove_machine(&self, name: &str) {
        let tr = self.tr();
        let address = RemoteTarget::new(name).address;
        if self.is_fused(&address) {
            self.set_fused(&address, false);
        }
        match enroll::forget_machine(&self.remote_paths(), name) {
            Ok(Some(machine)) => self.toast_done((tr.machine_removed)(&machine.name)),
            Ok(None) => {}
            Err(error) => self.toast_failed((tr.config_not_saved)(&error.to_string())),
        }
        self.refresh_machines();
        self.refresh_fused_machines();
    }

    /// Adds the SSH host typed under Add an SSH host, or `destination`.
    pub fn add_ssh_machine(&self, destination: Option<&str>) {
        let tr = self.tr();
        let destination = match destination {
            Some(destination) => destination.to_owned(),
            None => self
                .borrow()
                .settings_ui
                .machines
                .pairing
                .ssh
                .trim()
                .to_owned(),
        };
        if destination.is_empty() {
            return;
        }
        if !cmdterm_env::valid_ssh_destination(&destination) {
            self.borrow_mut().settings_ui.machines.pairing.ssh_error =
                Some((tr.ssh_invalid)(&destination));
            self.borrow_mut().dirty.settings = true;
            return;
        }
        let path = self.remote_paths().book();
        let mut book = book::Book::load(&path);
        let known = (book.machines.iter())
            .find(|m| m.kind == Kind::Ssh && m.addresses.first() == Some(&destination))
            .map(|m| m.name.clone());
        let name = known.unwrap_or_else(|| {
            book.upsert(Machine {
                name: ssh_name(&destination),
                kind: Kind::Ssh,
                addresses: vec![destination.clone()],
                projects: false,
                ..Machine::default()
            })
        });
        match book.save(&path) {
            Ok(()) => {
                let mut inner = self.borrow_mut();
                let pairing = &mut inner.settings_ui.machines.pairing;
                pairing.ssh.clear();
                pairing.ssh_error = None;
                drop(inner);
                self.toast_done((tr.ssh_added)(&name));
            }
            Err(error) => self.toast_failed((tr.config_not_saved)(&error.to_string())),
        }
        self.refresh_machines();
    }

    // --- pairing and single sign-on ------------------------------------------

    /// Starts a job: bumps the generation and shows `job`. Returns the
    /// generation the thread reports with, or `None` while another runs.
    fn start_job(&self, job: PairJob) -> Option<u64> {
        let mut inner = self.borrow_mut();
        let pairing = &inner.settings_ui.machines.pairing;
        if pairing.job.get().busy() {
            return None;
        }
        let started = pairing.generation.fetch_add(1, Ordering::AcqRel) + 1;
        pairing.job.set(job);
        inner.dirty.settings = true;
        Some(started)
    }

    /// Shows `text` as the job's failure.
    fn job_failed(&self, text: &str) {
        let mut inner = self.borrow_mut();
        let pairing = &inner.settings_ui.machines.pairing;
        pairing.generation.fetch_add(1, Ordering::AcqRel);
        pairing.job.set(PairJob::Failed(text.to_owned()));
        inner.dirty.settings = true;
    }

    /// The address under Add a machine, as the client dials it.
    fn typed_address(&self) -> Option<String> {
        let typed = self
            .borrow()
            .settings_ui
            .machines
            .form
            .address
            .trim()
            .to_owned();
        (!typed.is_empty()).then(|| book::with_port(&typed))
    }

    /// Pair my computer (`own`) and Join server: pairs with the machine
    /// at the typed address using the typed code, on a thread. Only a
    /// machine the user calls their own gets access back to this one.
    pub fn pair_machine(&self, own: bool) {
        let tr = self.tr();
        let Some(address) = self.typed_address() else {
            self.job_failed(tr.pair_needs_address);
            return;
        };
        let code = self
            .borrow()
            .settings_ui
            .machines
            .pairing
            .code
            .trim()
            .to_owned();
        if code.is_empty() {
            self.job_failed(tr.pair_needs_code);
            return;
        }
        let paths = self.remote_paths();
        let device = enroll::me(&paths, self.pairing_addresses());
        let Some(started) = self.start_job(PairJob::Pairing(address.clone())) else {
            return;
        };
        let (job, generation) = {
            let inner = self.borrow();
            let pairing = &inner.settings_ui.machines.pairing;
            (pairing.job.clone(), pairing.generation.clone())
        };
        let wake = self.redraw_handle();
        std::thread::spawn(move || {
            let result = match enroll::pair(&paths, &address, &code, device, own) {
                Ok((name, _)) => PairJob::Paired(name),
                Err(error) => PairJob::Failed((tr.pair_failed)(&reason(tr, &error.to_string()))),
            };
            PairingUi::set_if(&job, &generation, started, result);
            wake_up(&wake);
        });
    }

    /// Log in with single sign-on: fetches the key of the server at the
    /// typed address first. An unknown key is shown to compare, and
    /// trusting it goes on with the login.
    pub fn login_with_sso(&self) {
        let tr = self.tr();
        let Some(address) = self.typed_address() else {
            self.job_failed(tr.pair_needs_address);
            return;
        };
        let paths = self.remote_paths();
        let device = enroll::me(&paths, self.pairing_addresses());
        let Some(started) = self.start_job(PairJob::Asking(address.clone())) else {
            return;
        };
        let (job, generation, probe) = {
            let inner = self.borrow();
            let ui = &inner.settings_ui.machines;
            (
                ui.pairing.job.clone(),
                ui.pairing.generation.clone(),
                ui.probe.clone(),
            )
        };
        let wake = self.redraw_handle();
        std::thread::spawn(move || {
            let result = match cmdterm_remote::client::fetch_host_key(&paths, &address) {
                Ok((_, HostTrust::Trusted)) => log_in(
                    &paths,
                    &address,
                    device,
                    tr,
                    &job,
                    &generation,
                    started,
                    &wake,
                ),
                Ok((key, HostTrust::Unknown)) => {
                    probe.set(Probe::Unknown {
                        address: address.clone(),
                        key: Box::new(key),
                    });
                    PairJob::TrustFirst(address)
                }
                Ok((key, HostTrust::Changed)) => {
                    probe.set(Probe::Changed {
                        address,
                        fingerprint: key.fingerprint(),
                    });
                    PairJob::Idle
                }
                Err(error) => PairJob::Failed((tr.login_failed)(&reason(tr, &error.to_string()))),
            };
            PairingUi::set_if(&job, &generation, started, result);
            wake_up(&wake);
        });
    }

    /// Trust and log in, under a fetched server key: trusts it and logs in.
    pub fn trust_and_login(&self) {
        let address = match self.borrow().settings_ui.machines.pairing.job.get() {
            PairJob::TrustFirst(address) => address,
            _ => return,
        };
        self.trust_probed();
        let trusted = matches!(
            keys::known_hosts_list(&self.remote_paths().known_hosts()),
            Ok(list) if list.iter().any(|(known, _)| *known == address)
        );
        if !trusted {
            self.borrow()
                .settings_ui
                .machines
                .pairing
                .job
                .set(PairJob::Idle);
            return;
        }
        self.borrow_mut()
            .settings_ui
            .machines
            .pairing
            .job
            .set(PairJob::Idle);
        // Trust cleared the field; the login goes to the same machine.
        self.borrow_mut().settings_ui.machines.form.address = address;
        self.login_with_sso();
    }

    /// Cancel under a pairing or login: forgets the job. A login thread
    /// still waiting gives up when the server's login expires.
    pub fn cancel_pair_job(&self) {
        let mut inner = self.borrow_mut();
        let ui = &mut inner.settings_ui.machines;
        ui.pairing.generation.fetch_add(1, Ordering::AcqRel);
        if let PairJob::TrustFirst(address) = ui.pairing.job.get()
            && matches!(ui.probe.get(), Probe::Unknown { address: shown, .. } if shown == address)
        {
            ui.probe.set(Probe::Idle);
        }
        ui.pairing.job.set(PairJob::Idle);
        inner.dirty.settings = true;
    }

    /// Puts a login's code on the clipboard.
    pub fn copy_login_code(&self, code: String) {
        let tr = self.tr();
        let copied = self
            .borrow_mut()
            .settings_ui
            .machines
            .clipboard
            .write_text(code);
        match copied {
            Ok(()) => self.toast_done(tr.code_copied),
            Err(error) => self.toast_failed((tr.copy_failed)(&error.to_string())),
        }
    }

    // --- letting another device join -----------------------------------------

    /// Show a pairing code: serves this machine if it does not yet, then
    /// makes a code for the owner's account.
    pub fn show_pairing_code(&self) {
        let tr = self.tr();
        if self.borrow().serving.is_none() {
            self.set_serving(true);
        }
        let server = self.borrow().serving.as_ref().map(|s| s.server.clone());
        // Serving failed, and said so.
        let Some(server) = server else {
            return;
        };
        let made = server.invite(accounts::OWNER, Some("app"));
        // The addresses to type there include VPN ones once a scan found
        // them.
        let scan = self.borrow().settings_ui.machines.vpn.get();
        if scan.networks.is_empty() && !scan.scanning {
            self.refresh_vpn();
        }
        let mut inner = self.borrow_mut();
        let pairing = &mut inner.settings_ui.machines.pairing;
        match made {
            Ok(invite) => {
                let id = cmdterm_remote::pairing::parse_code(&invite.code)
                    .map(|code| code.id)
                    .unwrap_or_default();
                pairing.shown = Some(ShownCode {
                    code: invite.code,
                    id,
                });
                pairing.code_error = None;
            }
            Err(error) => {
                pairing.shown = None;
                pairing.code_error = Some((tr.code_failed)(&error));
            }
        }
        inner.dirty.settings = true;
    }

    /// Cancel under the code: it stops working at once.
    pub fn cancel_pairing_code(&self) {
        let shown = self.borrow_mut().settings_ui.machines.pairing.shown.take();
        if let Some(shown) = shown {
            let store =
                cmdterm_remote::pairing::CodeStore::new(self.remote_paths().pairing_codes());
            if let Err(error) = store.revoke(&shown.id) {
                self.toast_failed((self.tr().config_not_saved)(&error.to_string()));
            }
        }
        self.borrow_mut().dirty.settings = true;
    }

    /// Show advanced and Hide advanced.
    pub fn toggle_remote_advanced(&self) {
        let mut inner = self.borrow_mut();
        let pairing = &mut inner.settings_ui.machines.pairing;
        pairing.advanced = !pairing.advanced;
        inner.dirty.settings = true;
    }

    /// Takes in what the pairing and login threads did. One atomic load
    /// pair when nothing happened, so it is called per poll.
    pub(crate) fn poll_pairing(&self) {
        let changed = self.borrow().settings_ui.machines.pairing.job.changed();
        if !changed {
            return;
        }
        let job = self.borrow().settings_ui.machines.pairing.job.get();
        match &job {
            PairJob::Prompt { url, .. } => crate::forges::open_in_system_browser(url),
            PairJob::Paired(_) | PairJob::LoggedIn { .. } => {
                {
                    let mut inner = self.borrow_mut();
                    let ui = &mut inner.settings_ui.machines;
                    ui.pairing.code.clear();
                    ui.form.address.clear();
                }
                self.refresh_machines();
                self.check_machines();
                self.refresh_fused_machines();
            }
            _ => {}
        }
        let mut inner = self.borrow_mut();
        if inner.settings_ui.open {
            inner.dirty.settings = true;
        }
    }
}

/// Logs in to the trusted server at `address` with single sign-on, on the
/// calling thread, showing its prompt in `job` while it waits.
#[allow(clippy::too_many_arguments)]
fn log_in(
    paths: &cmdterm_remote::Paths,
    address: &str,
    device: enroll::PeerInfo,
    tr: &'static crate::i18n::Strings,
    job: &Shared<PairJob>,
    generation: &AtomicU64,
    started: u64,
    wake: &Arc<OnceLock<RedrawSignal>>,
) -> PairJob {
    match enroll::methods(paths, address) {
        Ok(methods) if !methods.oidc => {
            let name = if methods.server.name.is_empty() {
                address.to_owned()
            } else {
                methods.server.name
            };
            return PairJob::Failed((tr.sso_not_offered)(&name));
        }
        Ok(_) => {}
        Err(error) => return PairJob::Failed((tr.login_failed)(&reason(tr, &error.to_string()))),
    }
    let result = enroll::login(paths, address, device, |prompt| {
        let url = (prompt.verification_uri_complete.clone())
            .unwrap_or_else(|| prompt.verification_uri.clone());
        PairingUi::set_if(
            job,
            generation,
            started,
            PairJob::Prompt {
                url,
                code: prompt.user_code.clone(),
            },
        );
        wake_up(wake);
    });
    match result {
        Ok((name, joined)) => PairJob::LoggedIn {
            name,
            account: joined.account.name,
        },
        Err(error) => PairJob::Failed((tr.login_failed)(&reason(tr, &error.to_string()))),
    }
}
