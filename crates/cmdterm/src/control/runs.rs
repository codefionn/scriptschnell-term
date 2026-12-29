//! What `control run` commands use: the estimate a run waits on, the
//! watch over the processes of runs on this machine, and what a finished
//! run adds to the estimates table.

use super::bus::{Demand, Watched};
use super::{Control, Stream, Terminal};
use serde_json::{Value, json};

/// Below these a run counts as needing nothing: it never waits for room.
const RAM_FLOOR: u64 = 256 << 20;
const CORES_FLOOR: f64 = 0.5;

/// What the caller of `control run` said the command will use.
#[derive(Default)]
pub(super) struct Given {
    pub ram: Option<u64>,
    pub cores: Option<f64>,
    /// It runs inside another `control run`, whose estimate covers it.
    pub nested: bool,
    /// The compute environment it runs on, by name; `None` for the
    /// terminal's own machine.
    pub compute: Option<String>,
}

/// The process on the other end of a control connection, as this
/// machine's PID namespace numbers it.
#[cfg(target_os = "linux")]
pub(super) fn client_pid(stream: &Stream) -> Option<u32> {
    let cred = rustix::net::sockopt::socket_peercred(stream).ok()?;
    u32::try_from(cred.pid.as_raw_nonzero().get()).ok()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn client_pid(_stream: &Stream) -> Option<u32> {
    None
}

impl Control {
    /// What `request` will likely use: what its caller said, else what
    /// similar commands used before in `terminal`'s project and in
    /// environments of `kind`.
    pub(super) fn demand(
        &self,
        request: &super::bus::LockRequest,
        given: &Given,
        terminal: &Terminal,
        kind: &str,
    ) -> Demand {
        if given.nested {
            return Demand::default();
        }
        let learned = match (given.ram, given.cores) {
            (Some(_), Some(_)) => None,
            _ => (self.estimates).estimate(&request.command, &terminal.project, kind),
        };
        let ram = given.ram.or(learned.and_then(|e| e.ram)).unwrap_or(0);
        let mut cores = (given.cores)
            .or(learned.and_then(|e| e.cores))
            .unwrap_or(0.0);
        if request.cpus > 0 {
            cores = cores.min(f64::from(request.cpus));
        }
        let source = match (&learned, given.ram.is_some() || given.cores.is_some()) {
            (None, _) => "as the command said".to_owned(),
            (Some(e), said) => {
                let what = if e.closest >= 0.999 {
                    "this command"
                } else {
                    "similar commands"
                };
                let runs = match e.runs {
                    1 => "1 past run".to_owned(),
                    n => format!("{n} past runs"),
                };
                match said {
                    true => format!("as the command said and from {runs} of {what}"),
                    false => format!("from {runs} of {what}"),
                }
            }
        };
        Demand {
            ram: if ram < RAM_FLOOR { 0 } else { ram },
            cores: if cores < CORES_FLOOR { 0.0 } else { cores },
            source,
        }
    }

    /// `POST /v1/runs/done` with `{"shell": PID, "status": N, "cpu":
    /// SECONDS}`: the run of this terminal whose `control run` shell is PID
    /// ended with status N after its processes used SECONDS of CPU time.
    pub(super) fn run_done(&self, token: &str, body: &[u8]) -> super::Response {
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        let Some(shell) = body["shell"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
            return super::Response::error(400, "\"shell\" must be the PID of control run's shell");
        };
        let status = body["status"].as_u64().unwrap_or(0);
        let finished = self.lock().bus.finish(token, shell);
        let Some(finished) = finished else {
            return super::Response::json(200, &json!({ "recorded": false }));
        };
        // 126 and 127: the command did not start.
        let recorded = !matches!(status, 126 | 127);
        if recorded {
            self.estimates.record(crate::estimates::Run {
                command: finished.command,
                project: finished.project,
                kind: finished.kind.to_owned(),
                ram: finished.peak,
                cpu_secs: body["cpu"].as_f64(),
                secs: finished.secs,
                killed: status >= 128,
            });
        }
        super::Response::json(200, &json!({ "recorded": recorded }))
    }

    /// Reads what the processes of the runs on this machine hold now and
    /// what the machine has free, and lets in the runs that fit.
    pub(super) fn sample_runs(&self) {
        let (watched, busy) = {
            let state = self.lock();
            (state.bus.watched(), state.bus.busy())
        };
        if !busy {
            return;
        }
        let updates: Vec<(u64, Option<u32>, Option<u64>)> = (watched.iter())
            .map(|w| {
                let (found, used) = usage(w);
                (w.n, found, used)
            })
            .collect();
        let available = available();
        let mut state = self.lock();
        for (n, found, used) in updates {
            state.bus.set_used(n, found, used);
        }
        state.bus.set_available(available);
        drop(state);
        self.bus_changed.notify_all();
    }
}

/// Where run `w`'s shell is on this machine and what the processes it
/// started hold.
fn usage(w: &Watched) -> (Option<u32>, Option<u64>) {
    let found = w.found.or_else(|| proc::find_shell(w.client, w.shell));
    (found, found.map(|shell| proc::tree_memory(shell, w.client)))
}

fn available() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// Processes, read from `/proc`; on other systems nothing is found.
mod proc {
    use std::collections::HashSet;

    /// The `(PPid, NSpid, RssAnon + RssShmem)` of `pid`.
    fn status(pid: u32) -> Option<(u32, u32, u64)> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name))
                .map(|rest| rest.split_whitespace().collect::<Vec<_>>())
        };
        let ppid = field("PPid:")?.first()?.parse().ok()?;
        // The innermost namespace's number comes last.
        let ns = (field("NSpid:"))
            .and_then(|v| v.last()?.parse().ok())
            .unwrap_or(pid);
        let kib = |name: &str| -> u64 {
            field(name)
                .and_then(|v| v.first()?.parse().ok())
                .unwrap_or(0)
        };
        Some((ppid, ns, (kib("RssAnon:") + kib("RssShmem:")) * 1024))
    }

    /// The process among the first ancestors of `client` that its own
    /// namespace numbers `shell`.
    pub fn find_shell(client: u32, shell: u32) -> Option<u32> {
        let mut pid = client;
        for _ in 0..6 {
            let (ppid, _, _) = status(pid)?;
            if ppid <= 1 {
                return None;
            }
            let (_, ns, _) = status(ppid)?;
            if ns == shell {
                return Some(ppid);
            }
            pid = ppid;
        }
        None
    }

    fn children(pid: u32) -> Vec<u32> {
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            return Vec::new();
        };
        tasks
            .flatten()
            .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
            .flat_map(|text| {
                text.split_whitespace()
                    .filter_map(|n| n.parse().ok())
                    .collect::<Vec<u32>>()
            })
            .collect()
    }

    /// The memory the descendants of `shell` hold, without `client` and
    /// the processes between the two.
    pub fn tree_memory(shell: u32, client: u32) -> u64 {
        let mut skip = HashSet::from([client]);
        let mut pid = client;
        for _ in 0..6 {
            match status(pid) {
                Some((ppid, _, _)) if ppid != shell && ppid > 1 => {
                    skip.insert(ppid);
                    pid = ppid;
                }
                _ => break,
            }
        }
        let mut total = 0;
        let mut todo = children(shell);
        let mut seen = HashSet::new();
        while let Some(pid) = todo.pop() {
            if skip.contains(&pid) || !seen.insert(pid) {
                continue;
            }
            if let Some((_, _, rss)) = status(pid) {
                total += rss;
            }
            todo.extend(children(pid));
        }
        total
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_watch_finds_the_shell_and_sums_the_memory_of_the_command() {
        // sh -c 'sleep 30 & exec sleep 31' stands in for control run's
        // shell with its command; this process stands in for the client.
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 30 & sleep 31; :"])
            .spawn()
            .unwrap();
        let shell = child.id();
        std::thread::sleep(std::time::Duration::from_millis(200));
        // From a child of the shell, the walk up finds it.
        let sleeper = proc_children(shell)[0];
        assert_eq!(proc::find_shell(sleeper, shell), Some(shell));
        let used = proc::tree_memory(shell, u32::MAX);
        assert!(used > 0, "the sleeps hold some memory");
        // Without the client's branch, only the other sleep counts.
        assert!(proc::tree_memory(shell, sleeper) < used);
        let _ = child.kill();
        let _ = child.wait();
    }

    fn proc_children(pid: u32) -> Vec<u32> {
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
            .unwrap()
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect()
    }
}
