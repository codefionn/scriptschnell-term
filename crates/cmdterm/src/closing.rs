//! Closing tabs and panes: what still runs in their terminals, and the
//! question the app asks before it ends that. `ui/approval.rs` draws the
//! question in the approval overlay.

use crate::terminal_panel::{Freeze, TerminalPanel};
use crate::workspace::{LivePanel, Workspace};
use cmdterm_env::Environment;

/// Shells that lose nothing when they end at their prompt.
const SHELLS: [&str; 15] = [
    "sh",
    "bash",
    "dash",
    "ash",
    "zsh",
    "fish",
    "ksh",
    "mksh",
    "tcsh",
    "csh",
    "nu",
    "elvish",
    "xonsh",
    "pwsh",
    "powershell",
];

/// Shell flags whose value is an argument of its own and starts no program
/// that the shell ends with.
const VALUE_FLAGS: [&str; 8] = [
    "--rcfile",
    "--init-file",
    "--init-command",
    "-C",
    "-o",
    "-O",
    "--config",
    "-ExecutionPolicy",
];

/// What the user asked to close in the active worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    /// The pane of the panel with this id.
    Pane(u64),
    /// The tab at this index.
    Tab(usize),
    /// Every tab but the one at this index.
    OtherTabs(usize),
}

/// What would end with a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    /// The command line, or the terminal's title where the app cannot read
    /// one.
    pub name: String,
    /// False when the shell runs out of the app's sight, such as over SSH
    /// or in a container, and marks no prompts: it may be idle.
    pub certain: bool,
}

/// A close that waits for the user's answer.
#[derive(Clone, Debug)]
pub struct Closing {
    pub what: Close,
    /// The panels to close, by id: tabs may move while the question waits.
    panels: Vec<u64>,
    pub running: Vec<Running>,
}

impl Workspace {
    /// Closes `what`, after a question when a program still runs in it.
    pub fn ask_close(&self, what: Close) {
        let (panels, running) = self.with_active(|live| {
            let Some(live) = live else {
                return (Vec::new(), Vec::new());
            };
            let panels = match what {
                Close::Pane(id) => vec![id],
                Close::Tab(index) => live.panels_of_tabs(|tab| tab == index),
                Close::OtherTabs(index) => live.panels_of_tabs(|tab| tab != index),
            };
            let running = (panels.iter())
                .filter_map(|id| match &live.panel(*id)?.1 {
                    LivePanel::Terminal(terminal) => terminal.running(),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (panels, running)
        });
        let closing = Closing {
            what,
            panels,
            running,
        };
        if closing.running.is_empty() {
            self.close(&closing);
            return;
        }
        let mut inner = self.borrow_mut();
        inner.closing = Some(closing);
        inner.dirty.approval = true;
    }

    /// Answers the question of [`Self::ask_close`].
    pub fn answer_close(&self, close: bool) {
        let closing = {
            let mut inner = self.borrow_mut();
            inner.dirty.approval = true;
            inner.closing.take()
        };
        if let Some(closing) = closing.filter(|_| close) {
            self.close(&closing);
        }
    }

    fn close(&self, closing: &Closing) {
        match closing.what {
            Close::Pane(id) => self.close_panel(id),
            Close::Tab(_) | Close::OtherTabs(_) => self.close_panels(&closing.panels),
        }
    }
}

impl TerminalPanel {
    /// What ends with this terminal, or `None` when its program exited, its
    /// shell waits at a prompt or its agent is idle in a session that can be
    /// resumed. Jobs a shell runs in the background do not count. Cold:
    /// reads the process table.
    pub fn running(&self) -> Option<Running> {
        if self.session.exit_code().is_some() || self.idle_agent() {
            return None;
        }
        let certain = |name: String| {
            Some(Running {
                name,
                certain: true,
            })
        };
        // An agent that resumes with input waiting for it goes on working.
        if self.freeze_state() != Freeze::Live {
            return certain(self.title());
        }
        if let Some(command) = &self.command
            && !idle_shell(command)
        {
            return certain(self.title());
        }
        // Nothing was started in a shell that got no input. What its startup
        // files run is no loss.
        if !self.attached && !self.session.got_input() {
            return None;
        }
        // Without an environment the terminal only waits for one.
        let (env, _) = self.session_env.as_ref()?;
        if on_this_machine(env) {
            let command = self.local_program()?;
            let agent = self.agent_session.borrow().is_some();
            return certain(if agent || command.is_empty() {
                self.title()
            } else {
                command
            });
        }
        if self.agent_session.borrow().is_some() {
            return certain(self.title());
        }
        match self.session.input().at_prompt() {
            Some(true) => None,
            Some(false) => certain(self.title()),
            None => Some(Running {
                name: self.title(),
                certain: false,
            }),
        }
    }

    /// The command line of the program the shell on this machine runs, empty
    /// when it cannot be read. `None` while the shell reads commands itself.
    #[cfg(unix)]
    fn local_program(&self) -> Option<String> {
        // A plain shell leads the terminal's session, so it has no group
        // here. One in a sandbox has its own, below the sandbox's program.
        let argv = command_of(self.session.foreground_group()?);
        if idle_shell(&argv) {
            return None;
        }
        let Some((program, args)) = argv.split_first() else {
            return Some(String::new());
        };
        let mut line = base_name(program).to_owned();
        for arg in args {
            line.push(' ');
            line.push_str(arg);
        }
        Some(line)
    }

    /// Windows has no foreground group: whatever runs below the shell counts,
    /// except other shells and the programs of consoles and the sandbox.
    #[cfg(windows)]
    fn local_program(&self) -> Option<String> {
        const HELPERS: [&str; 5] = [
            "cmd",
            "conhost",
            "openconsole",
            "scriptschnell-term-sandbox",
            "scriptschnell-term-proxy-bridge",
        ];
        cmdterm_env::pty::descendants(self.session.child_pid()?)
            .into_iter()
            .map(|program| program_name(&program))
            .find(|name| !SHELLS.contains(&name.as_str()) && !HELPERS.contains(&name.as_str()))
    }
}

/// Whether the processes of `env` are processes of this machine that the app
/// can see: a container's belong to its engine.
fn on_this_machine(env: &Environment) -> bool {
    match env {
        Environment::Local => true,
        Environment::Sandbox(sandbox) => on_this_machine(&sandbox.host),
        _ => false,
    }
}

/// The arguments of the leader of process group `group`, empty when it is
/// gone.
#[cfg(unix)]
fn command_of(group: i32) -> Vec<String> {
    if cfg!(target_os = "linux") {
        let line = std::fs::read(format!("/proc/{group}/cmdline")).unwrap_or_default();
        return line
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
    }
    let line = Environment::Local
        .command("ps")
        .args(["-o", "command=", "-p", &group.to_string()])
        .stdout()
        .unwrap_or_default();
    String::from_utf8_lossy(&line)
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Whether `argv` starts a shell that reads commands from the terminal, not
/// one that runs a script or a command.
fn idle_shell(argv: &[String]) -> bool {
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    let name = program_name(program);
    // `cmd /K` and `cmd /C` run a command, which starts with no dash.
    if !SHELLS.contains(&name.as_str()) && name != "cmd" {
        return false;
    }
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if VALUE_FLAGS.contains(&arg.as_str()) {
            args.next();
        } else if !arg.starts_with('-') {
            return false;
        }
    }
    true
}

/// `program` without its folders.
fn base_name(program: &str) -> &str {
    program.rsplit(['/', '\\']).next().unwrap_or(program)
}

/// The name of `program` in lower case, without its folders, the dash of a
/// login shell and `.exe`.
fn program_name(program: &str) -> String {
    let name = base_name(program).trim_start_matches('-').to_lowercase();
    name.strip_suffix(".exe").map(str::to_owned).unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::idle_shell;

    fn idle(line: &str) -> bool {
        let argv: Vec<String> = line.split(' ').map(str::to_owned).collect();
        idle_shell(&argv)
    }

    #[test]
    fn only_a_shell_that_reads_commands_is_idle() {
        for line in [
            "sh",
            "-zsh",
            "/usr/bin/fish -i",
            "bash --login -i",
            "bash --rcfile /tmp/rc -i",
            r"C:\pf\PowerShell\7\pwsh.exe -NoLogo",
            "cmd.exe",
        ] {
            assert!(idle(line), "{line}");
        }
        for line in [
            "",
            "sleep 30",
            "sh build.sh",
            "/bin/sh ./script",
            "bash -c make",
            "zsh -lc make",
            "cmd.exe /K build.bat",
            "vim",
        ] {
            assert!(!idle(line), "{line}");
        }
    }
}
