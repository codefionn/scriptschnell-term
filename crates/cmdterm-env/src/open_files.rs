//! How many files this process may have open.
//!
//! Login sessions start programs with a soft limit of 1024 on Linux and 256 on
//! macOS, because `select` can't watch higher descriptors, and a hard limit far
//! above it that a program may raise itself to. The app needs that: it holds a
//! PTY for every terminal, and every connection a sandbox opens through the
//! proxy takes four to six descriptors. Once they run out, the graphics driver
//! cannot take the next frame from the compositor and reports it as out of
//! memory, which ends the app.
//!
//! Limits are inherited, so the processes this one starts get the soft limit
//! back that it was started with.

#![allow(unsafe_code)]

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::OnceLock;

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// The limit this process started with, once [`raise_open_file_limit`] raised it.
static INHERITED: OnceLock<Rlimit> = OnceLock::new();

/// Most descriptors a process can ask for: macOS refuses a soft limit above
/// `OPEN_MAX`, even when the hard limit is unlimited.
const MOST: Option<u64> = if cfg!(target_os = "macos") {
    Some(10_240)
} else {
    None
};

/// The soft limit to ask for, or `None` when `limit` is already that high.
/// In a limit, `None` stands for unlimited.
fn raised(limit: &Rlimit, most: Option<u64>) -> Option<Rlimit> {
    let target = match (limit.maximum, most) {
        (Some(hard), Some(most)) => Some(hard.min(most)),
        (hard, most) => hard.or(most),
    };
    let higher = match (limit.current, target) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(soft), Some(target)) => soft < target,
    };
    higher.then_some(Rlimit {
        current: target,
        maximum: limit.maximum,
    })
}

/// Raises this process's limit on open files as far as it may. Call it once at
/// the start, before other threads start processes.
pub fn raise_open_file_limit() -> io::Result<()> {
    let limit = getrlimit(Resource::Nofile);
    let Some(higher) = raised(&limit, MOST) else {
        return Ok(());
    };
    setrlimit(Resource::Nofile, higher)?;
    let _ = INHERITED.set(limit);
    Ok(())
}

/// Starts `command` with the limit this process was started with. Does nothing
/// when the limit was not raised.
pub(crate) fn restore_in(command: &mut Command) {
    let Some(limit) = INHERITED.get() else {
        return;
    };
    let soft = limit.current;
    // SAFETY: the hook runs between fork and exec, so it may only call
    // async-signal-safe functions and must not allocate. `getrlimit` and
    // `setrlimit` are plain system calls, and the hook captures one number.
    unsafe {
        command.pre_exec(move || {
            let maximum = getrlimit(Resource::Nofile).maximum;
            // A child that keeps the higher limit still works.
            let _ = setrlimit(
                Resource::Nofile,
                Rlimit {
                    current: soft,
                    maximum,
                },
            );
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::Environment;
    use crate::pty::{CommandBuilder, Pty, PtySize};

    fn limit(current: Option<u64>, maximum: Option<u64>) -> Rlimit {
        Rlimit { current, maximum }
    }

    #[test]
    fn the_soft_limit_goes_up_to_the_hard_one() {
        let soft = |l: Option<Rlimit>| l.map(|l| l.current);
        let usual = limit(Some(1024), Some(524_288));
        assert_eq!(soft(raised(&usual, None)), Some(Some(524_288)));
        assert_eq!(soft(raised(&usual, Some(10_240))), Some(Some(10_240)));
        let open_ended = limit(Some(256), None);
        assert_eq!(soft(raised(&open_ended, Some(10_240))), Some(Some(10_240)));
        assert_eq!(soft(raised(&open_ended, None)), Some(None));
        assert!(raised(&limit(Some(4096), Some(4096)), None).is_none());
        assert!(raised(&limit(Some(20_000), None), Some(10_240)).is_none());
        assert!(raised(&limit(None, None), Some(10_240)).is_none());
    }

    #[test]
    fn children_keep_the_limit_the_app_started_with() {
        let before = getrlimit(Resource::Nofile);
        setrlimit(Resource::Nofile, limit(Some(1000), before.maximum)).unwrap();
        raise_open_file_limit().unwrap();
        assert!(getrlimit(Resource::Nofile).current.is_none_or(|n| n > 1000));

        let script = "ulimit -Sn";
        let out = Environment::Local
            .command("sh")
            .args(["-c", script])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1000");

        let pty = Pty::open(PtySize::default()).unwrap();
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", script]);
        let mut child = pty.spawn(&command).unwrap();
        let mut text = String::new();
        pty.reader().unwrap().read_to_string(&mut text).unwrap();
        child.wait().unwrap();
        assert_eq!(text.trim(), "1000");
    }
}
