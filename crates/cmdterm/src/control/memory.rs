//! Warnings to agents that work while memory runs short: this machine's
//! memory and swap, and the scope of every terminal in a sandbox on this
//! machine, which holds only its share ([`cmdterm_env::cpu::CpuLimit::memory`]).
//!
//! A thread reads them every few seconds. [`crate::memory::Trend`] estimates
//! from the last minute when each runs out. When the machine's budget runs
//! short, every working agent gets a message in its inbox; when a sandboxed
//! terminal's does, the working agents of that sandbox get one. Their hooks
//! hand it over with their next tool call. Agents at their prompt get none:
//! they start nothing. The same level is told again after [`TELL_AGAIN`]
//! at the earliest, a worse one at once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Weak;
use std::time::{Duration, Instant};

use super::{Control, bus};
use crate::memory::{Estimate, Scarcity, Trend, Usage};

/// How often the thread reads what the processes of `control run`
/// commands hold, for their estimates and for letting waiting runs in.
const RUNS_EVERY: Duration = Duration::from_secs(1);

/// How long memory that stays short at the same level goes untold.
const TELL_AGAIN: Duration = Duration::from_secs(10 * 60);

/// What the watch thread keeps between readings.
#[derive(Default)]
pub(super) struct Watch {
    machine: Trend,
    told_machine: Option<Told>,
    /// By the scope's cgroup directory.
    scopes: HashMap<PathBuf, Trend>,
    /// By the sandbox's worktree.
    told_sandboxes: HashMap<PathBuf, Told>,
}

/// The last warning about one budget.
#[derive(Clone, Copy)]
struct Told {
    scarcity: Scarcity,
    at: Instant,
}

/// Whether agents hear about `scarcity` now, given the last warning, which
/// this updates. Memory that recovered forgets it.
fn due(told: &mut Option<Told>, scarcity: Scarcity, now: Instant) -> bool {
    if scarcity == Scarcity::Plenty {
        *told = None;
        return false;
    }
    if let Some(last) = told
        && scarcity <= last.scarcity
        && now.saturating_duration_since(last.at) < TELL_AGAIN
    {
        return false;
    }
    *told = Some(Told { scarcity, at: now });
    true
}

/// Starts the thread that reads memory and warns agents, until the
/// control socket is gone.
pub(super) fn spawn(control: Weak<Control>) {
    let _ = std::thread::Builder::new()
        .name("cmdterm-memory-watch".into())
        .spawn(move || {
            let mut watch = Watch::default();
            let mut tick = 0u32;
            loop {
                std::thread::sleep(RUNS_EVERY);
                let Some(control) = control.upgrade() else {
                    return;
                };
                control.sample_runs();
                control.prompt_waiting();
                tick += 1;
                if !tick.is_multiple_of((crate::memory::SAMPLE_EVERY.as_secs() as u32).max(1)) {
                    continue;
                }
                let machine = std::fs::read_to_string("/proc/meminfo")
                    .ok()
                    .and_then(|text| crate::memory::machine_usage(&text));
                control.watch_memory(&mut watch, Instant::now(), machine, |pid| {
                    let dir = crate::memory::scope_of(pid)?;
                    let usage = crate::memory::scope_usage(&dir);
                    Some((dir, usage))
                });
            }
        });
}

impl Control {
    /// Adds a reading of the machine's budget and of the scope of every
    /// sandboxed terminal, which `scope` gives for the terminal's process
    /// as its cgroup directory and budget, and warns working agents where
    /// memory runs short. Returns the ids of the agents it told.
    pub(super) fn watch_memory(
        &self,
        watch: &mut Watch,
        now: Instant,
        machine: Option<Usage>,
        scope: impl Fn(u32) -> Option<(PathBuf, Option<Usage>)>,
    ) -> Vec<String> {
        let processes = self.lock().bus.sandbox_processes();
        // The worst estimate of each sandbox's terminals.
        let mut sandboxes: HashMap<PathBuf, Estimate> = HashMap::new();
        let mut seen = Vec::new();
        for (worktree, pid) in processes {
            let Some((dir, usage)) = scope(pid) else {
                continue;
            };
            if seen.contains(&dir) {
                continue;
            }
            let estimate = watch
                .scopes
                .entry(dir.clone())
                .or_default()
                .push(now, usage);
            seen.push(dir);
            let worst = sandboxes.entry(worktree).or_default();
            if estimate.scarcity > worst.scarcity {
                *worst = estimate;
            }
        }
        watch.scopes.retain(|dir, _| seen.contains(dir));
        (watch.told_sandboxes).retain(|worktree, _| sandboxes.contains_key(worktree));
        let machine = watch.machine.push(now, machine);

        let mut told = Vec::new();
        let mut state = self.lock();
        if due(&mut watch.told_machine, machine.scarcity, now) {
            told.extend(state.bus.tell_working(|_| true, &machine_text(&machine)));
        }
        for (worktree, estimate) in &sandboxes {
            let mut last = watch.told_sandboxes.get(worktree).copied();
            if due(&mut last, estimate.scarcity, now) {
                let reaches = |terminal: &super::Terminal| {
                    bus::local_sandbox(terminal) && terminal.worktree == *worktree
                };
                told.extend(state.bus.tell_working(reaches, &sandbox_text(estimate)));
            }
            match last {
                Some(last) => watch.told_sandboxes.insert(worktree.clone(), last),
                None => watch.told_sandboxes.remove(worktree),
            };
        }
        drop(state);
        if !told.is_empty() {
            self.bus_changed.notify_all();
        }
        told
    }
}

/// What to do about it, the same for both warnings.
const ADVICE: &str = "Start no new builds, test runs or subagents in parallel, let the running ones finish and stop the ones you do not need. Run builds and tests through `sh ~/.local/share/cmdterm/control run -- COMMAND`, which starts each once its estimated memory is free.";

/// The warning about this machine's memory and swap.
fn machine_text(estimate: &Estimate) -> String {
    format!(
        "{}Memory is running short on this machine: {} of {} memory and swap left{}. When it runs out, the system ends processes, which can include you. {ADVICE}",
        urgent(estimate),
        size(estimate.left),
        size(estimate.limit),
        rate(estimate),
    )
}

/// The warning about the scope of a terminal in the agent's sandbox.
fn sandbox_text(estimate: &Estimate) -> String {
    format!(
        "{}Memory is running short in a terminal of your sandbox: {} of the {} of memory and swap it may hold left{}. When it runs out, the kernel ends the process that holds the most there. {ADVICE}",
        urgent(estimate),
        size(estimate.left),
        size(estimate.limit),
        rate(estimate),
    )
}

fn urgent(estimate: &Estimate) -> &'static str {
    if estimate.scarcity == Scarcity::Critical {
        "Urgent: "
    } else {
        ""
    }
}

/// When the budget runs out at its current rate, as the end of a clause.
fn rate(estimate: &Estimate) -> String {
    match estimate.to_full {
        Some(left) if left < Duration::from_secs(60) => {
            ", and at the current rate it runs out within a minute".into()
        }
        Some(left) => format!(
            ", and at the current rate it runs out in about {} minutes",
            left.as_secs().div_ceil(60)
        ),
        None => String::new(),
    }
}

/// `bytes` in GiB, or MiB below one GiB.
fn size(bytes: u64) -> String {
    const MIB: f64 = (1u64 << 20) as f64;
    const GIB: f64 = (1u64 << 30) as f64;
    let bytes = bytes as f64;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes / GIB)
    } else {
        format!("{:.0} MiB", bytes / MIB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{Attention, TerminalSession};
    use cmdterm_env::Environment;
    use std::sync::Arc;

    const GIB: u64 = 1 << 30;

    /// A terminal whose program reports an agent turn as `state` and waits.
    fn agent(state: &str, expect: Attention) -> TerminalSession {
        let script = format!(
            "printf '\\033]1337;SetUserVar=cmdterm_agent=%s\\007' \"$(printf {state} | base64)\"; sleep 30"
        );
        let size = crate::term::TermSize {
            cols: 40,
            rows: 5,
            pixel_width: 0,
            pixel_height: 0,
        };
        let command = Environment::Local
            .command("sh")
            .args(["-c", &script])
            .to_pty();
        let session = TerminalSession::spawn(
            1,
            command,
            size,
            crate::term::TermColors::default(),
            Arc::new(|| {}),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.attention() != expect {
            assert!(Instant::now() < deadline, "never {expect:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        session
    }

    fn terminal(worktree: &str, kind: &'static str) -> super::super::Terminal {
        super::super::Terminal {
            project_id: Some(1),
            project: "app".into(),
            worktree: worktree.into(),
            machine: "local".into(),
            kind,
        }
    }

    /// Working agents hear about the scope of their own sandbox running
    /// short, and all of them about the machine; agents at their prompt
    /// hear nothing, and a level already told stays untold.
    #[cfg(unix)]
    #[test]
    fn working_agents_hear_when_memory_runs_short() {
        let control = Control::new(
            PathBuf::new(),
            PathBuf::new(),
            std::path::Path::new(""),
            Box::new(|| {}),
        );
        let agents = [
            ("/src/a", "sandbox", "busy", Attention::Busy),
            ("/src/a", "sandbox", "done", Attention::Done),
            ("/src/b", "sandbox", "busy", Attention::Busy),
            ("/src/c", "local", "busy", Attention::Busy),
        ];
        let mut tokens = Vec::new();
        let mut sessions = Vec::new();
        for (pid, (worktree, kind, state, expect)) in (1..).zip(agents) {
            let session = agent(state, expect);
            let token = control.register(terminal(worktree, kind));
            control.attach(&token, session.status(), session.input());
            control.set_pid(&token, Some(pid));
            let join = bus::Join {
                agent: Some("claude".into()),
                ..bus::Join::default()
            };
            control.lock().bus.join(&token, join).unwrap();
            tokens.push(token);
            sessions.push(session);
        }
        let id = |n: usize| control.lock().bus.peer(&tokens[n]).unwrap().id.clone();
        let plenty = Some(Usage {
            used: 4 * GIB,
            limit: 16 * GIB,
        });
        let short = Some(Usage {
            used: 15 * GIB + GIB / 2,
            limit: 16 * GIB,
        });
        // The two terminals of sandbox a have a scope each; the one at its
        // prompt runs short.
        let scope = |pid: u32| {
            let usage = if pid == 2 { short } else { plenty };
            Some((PathBuf::from(format!("/cgroup/{pid}")), usage))
        };
        let mut watch = Watch::default();
        let start = Instant::now();
        let told = control.watch_memory(&mut watch, start, plenty, scope);
        assert_eq!(told, [id(0)]);
        let inbox = control.lock().bus.take(&tokens[0], false).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].from, bus::APP_SENDER);
        assert!(inbox[0].text.starts_with("Urgent: Memory is running short in a terminal of your sandbox: 512 MiB of the 16.0 GiB"), "{}", inbox[0].text);
        assert!(
            control
                .lock()
                .bus
                .take(&tokens[1], false)
                .unwrap()
                .is_empty()
        );

        // The same level goes untold until it gets worse or time passed.
        let later = start + Duration::from_secs(5);
        assert!(
            control
                .watch_memory(&mut watch, later, plenty, scope)
                .is_empty()
        );
        let much_later = start + TELL_AGAIN;
        assert_eq!(
            control.watch_memory(&mut watch, much_later, plenty, scope),
            [id(0)]
        );

        // The machine runs short: every working agent hears it.
        let mut told = control.watch_memory(&mut watch, much_later, short, scope);
        told.sort();
        let mut working = vec![id(0), id(2), id(3)];
        working.sort();
        assert_eq!(told, working);
        let inbox = control.lock().bus.take(&tokens[3], false).unwrap();
        assert!(
            inbox[0].text.contains("on this machine"),
            "{}",
            inbox[0].text
        );
        for session in &sessions {
            session.kill();
        }
    }
}
