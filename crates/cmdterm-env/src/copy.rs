//! Copying files from this machine into any environment, and between any
//! two environments.
//!
//! A `tar -c` streams into `tar -x` run in the target, so the same code
//! reaches SSH hosts, remote machines, VMs, containers and sandboxes. Each
//! side runs as a command of its own environment, so a sandbox's side reads
//! and writes only what that sandbox may.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::thread;

use crate::{CommandError, Environment};

/// Creates the destination directory, expanding a leading `~` to the
/// target's home, then unpacks stdin into it. Git for Windows' `tar` cannot
/// change into a path such as `C:\x`, so where `cygpath` exists the path
/// becomes `/c/x` first.
const UNPACK: &str = "d=$1; case $d in '~') d=$HOME ;; '~/'*) d=$HOME/${d#'~/'} ;; esac; \
if command -v cygpath >/dev/null 2>&1; then d=$(cygpath -u -- \"$d\") || exit 1; fi; \
mkdir -p -- \"$d\" && exec tar -xf - -C \"$d\"";

impl Environment {
    /// Copies the local file or directory `source` into the directory
    /// `dest_dir` of this environment, keeping its name. `dest_dir` may start
    /// with `~`. Paths matching an `exclude` pattern (tar `--exclude`
    /// syntax) are left out.
    pub fn copy_in(
        &self,
        source: &Path,
        dest_dir: &str,
        exclude: &[&str],
    ) -> Result<(), CommandError> {
        let parent = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = source.file_name().ok_or_else(|| {
            CommandError::Spawn(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no file name", source.display()),
            ))
        })?;
        let mut pack = Environment::Local
            .command("tar")
            .args(exclude.iter().map(|pattern| format!("--exclude={pattern}")))
            .arg("-cf")
            .arg("-")
            .arg("-C")
            .arg(parent)
            .arg("--")
            .arg(name)
            .to_std();
        pack.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut pack = pack.spawn().map_err(CommandError::Spawn)?;
        let mut unpack = self
            .command("sh")
            .args(["-c", UNPACK, "sh", dest_dir])
            .to_std();
        unpack
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut unpack = match unpack.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = pack.kill();
                let _ = pack.wait();
                return Err(CommandError::Spawn(error));
            }
        };
        // Both sides' stderr is read while they run: a tar that warns more
        // than a pipe holds would otherwise block forever.
        let pack_err = drain_tail(pack.stderr.take().expect("piped stderr"));
        let unpack_err = drain_tail(unpack.stderr.take().expect("piped stderr"));
        let mut tar_out = pack.stdout.take().expect("piped stdout");
        let mut sink = unpack.stdin.take().expect("piped stdin");
        let pump = thread::spawn(move || io::copy(&mut tar_out, &mut sink));
        let unpacked = unpack.wait().map_err(CommandError::Spawn)?;
        let _ = pump.join();
        let packed = pack.wait().map_err(CommandError::Spawn)?;
        let failure = |code: Option<i32>, stderr: Vec<u8>| CommandError::Failed {
            code,
            stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
        };
        let pack_err = pack_err.join().unwrap_or_default();
        let unpack_err = unpack_err.join().unwrap_or_default();
        // A failed target side, such as an ssh that could not connect, also
        // ends the local tar with a broken pipe, so its error comes first.
        // The local tar's own message follows when it wrote one.
        if !unpacked.success() {
            let mut stderr = unpack_err;
            if !packed.success() && !pack_err.is_empty() {
                stderr.extend_from_slice(b"\n");
                stderr.extend_from_slice(&pack_err);
            }
            return Err(failure(unpacked.code(), stderr));
        }
        if !packed.success() {
            return Err(failure(packed.code(), pack_err));
        }
        Ok(())
    }
}

/// A POSIX shell function `x` that prints `$1` with a leading `~` expanded
/// to the home there. Every script below defines it first; scripts of other
/// modules that take paths from users may too.
pub const EXPAND_HOME: &str = "x() { case $1 in '~') r=$HOME ;; '~/'*) r=$HOME/${1#'~/'} ;; *) r=$1 ;; esac; printf '%s' \"$r\"; }; ";

/// Changes into the base directory `$1` when one is given, then packs
/// the file or directory `$2` (relative to it, or absolute) with the
/// `tar` options after it. Exits with [`PACK_MISSING`] when either is
/// missing. As in [`UNPACK`], `cygpath` turns `C:\x` into `/c/x` for Git for
/// Windows' `tar`.
const PACK: &str = "b=$(x \"$1\"); s=$(x \"$2\"); shift 2; \
if [ -n \"$b\" ]; then cd -- \"$b\" || exit 3; fi; \
[ -e \"$s\" ] || [ -L \"$s\" ] || { echo \"$s: no such file or directory\" >&2; exit 3; }; \
if command -v cygpath >/dev/null 2>&1; then s=$(cygpath -u -- \"$s\") || exit 1; fi; \
p=$(dirname -- \"$s\") && n=$(basename -- \"$s\") || exit 3; \
exec tar \"$@\" -cf - -C \"$p\" -- \"$n\"";

/// The exit status of [`PACK`] for a missing base or source.
pub const PACK_MISSING: i32 = 3;

/// Changes into the base directory `$1` when one is given, creates the
/// destination directory `$2` (relative to it, or absolute) and unpacks
/// stdin into it. With `$3` set to 1 it first removes what the destination
/// holds under the name `$4`, so the copy replaces it instead of merging
/// into it.
const UNPACK_AT: &str = "b=$(x \"$1\"); d=$(x \"$2\"); \
if [ -n \"$b\" ]; then cd -- \"$b\" || exit 3; fi; \
if command -v cygpath >/dev/null 2>&1; then d=$(cygpath -u -- \"$d\") || exit 1; fi; \
mkdir -p -- \"$d\" || exit 1; \
if [ \"$3\" = 1 ]; then rm -rf -- \"$d/$4\" || exit 1; fi; \
exec tar -xf - -C \"$d\"";

/// One side of [`transfer`]: an environment and the directory relative
/// paths there start from. `None` (or an empty base) leaves them to the
/// command's own working directory, the home on most machines. A base may
/// start with `~`.
#[derive(Clone, Copy, Debug)]
pub struct TransferSide<'a> {
    pub env: &'a Environment,
    pub base: Option<&'a str>,
}

/// How [`transfer`] copies.
#[derive(Clone, Debug, Default)]
pub struct TransferOptions {
    /// Paths left out, in tar `--exclude` syntax.
    pub exclude: Vec<String>,
    /// Removes the destination's file or directory of the same name first,
    /// so the copy ends up equal to the source instead of merged into it.
    pub replace: bool,
}

/// The name a copy of `source` gets: its last component. `None` for a
/// path without one, such as `/`, `.`, `..` or `~`, which [`transfer`]
/// refuses.
pub fn copied_name(source: &str) -> Option<&str> {
    let trimmed = source.trim_end_matches('/');
    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    (!name.is_empty() && name != "." && name != ".." && name != "~").then_some(name)
}

/// Copies the file or directory `source` of `from` into the directory
/// `dest_dir` of `to`, keeping its name. Relative paths start at each
/// side's base, and both may start with `~`. `tar` and `sh` must exist on
/// both sides. Each side runs as a command of its environment, so a
/// sandboxed side can read or write only what its sandbox lets it.
pub fn transfer(
    from: TransferSide<'_>,
    source: &str,
    to: TransferSide<'_>,
    dest_dir: &str,
    options: &TransferOptions,
) -> Result<(), CommandError> {
    let pack = pack_command(from, source, &options.exclude)?;
    let unpack = unpack_command(to, dest_dir, options.replace.then_some(source))?;
    pipe_commands(&pack, &unpack)
}

fn invalid(message: String) -> CommandError {
    CommandError::Spawn(io::Error::new(io::ErrorKind::InvalidInput, message))
}

/// The sending half of [`transfer`]: a `tar -c` of `source` on `side`,
/// leaving out `exclude`, that exits with 3 when the source is missing.
pub fn pack_command(
    side: TransferSide<'_>,
    source: &str,
    exclude: &[String],
) -> Result<crate::EnvCommand, CommandError> {
    if source.is_empty() {
        return Err(invalid("name what to copy".into()));
    }
    if copied_name(source).is_none() {
        return Err(invalid(format!(
            "{source} has no name of its own; name the folder itself"
        )));
    }
    let script = format!("{EXPAND_HOME}{PACK}");
    Ok(side
        .env
        .command("sh")
        .args(["-c", script.as_str(), "sh"])
        .arg(side.base.unwrap_or_default())
        .arg(source)
        .args(exclude.iter().map(|pattern| format!("--exclude={pattern}"))))
}

/// The receiving half of [`transfer`]: creates `dest_dir` on `side` and
/// unpacks stdin into it. With `replace` naming the source, what
/// `dest_dir` holds under the source's name goes first.
pub fn unpack_command(
    side: TransferSide<'_>,
    dest_dir: &str,
    replace: Option<&str>,
) -> Result<crate::EnvCommand, CommandError> {
    if dest_dir.is_empty() {
        return Err(invalid("name where to copy to".into()));
    }
    let name = match replace {
        Some(source) => Some(copied_name(source).ok_or_else(|| {
            invalid(format!(
                "{source} has no name of its own; name the folder itself"
            ))
        })?),
        None => None,
    };
    let script = format!("{EXPAND_HOME}{UNPACK_AT}");
    Ok(side
        .env
        .command("sh")
        .args(["-c", script.as_str(), "sh"])
        .arg(side.base.unwrap_or_default())
        .arg(dest_dir)
        .arg(if name.is_some() { "1" } else { "0" })
        .arg(name.unwrap_or_default()))
}

/// Streams the stdout of `pack` into the stdin of `unpack`, such as a
/// `tar -c` into a `tar -x` that callers built for a machine
/// [`transfer`]'s POSIX scripts do not fit, like a Windows host. An error
/// names the side that failed: the sending one when it exited with 3 (its
/// source is missing), else the receiving one first.
pub fn pipe_commands(
    pack: &crate::EnvCommand,
    unpack: &crate::EnvCommand,
) -> Result<(), CommandError> {
    let mut pack = pack.to_std();
    pack.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut unpack = unpack.to_std();
    unpack
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    pipe(pack, unpack)
}

/// Runs `pack` into `unpack` and reports the side that failed.
fn pipe(
    mut pack: std::process::Command,
    mut unpack: std::process::Command,
) -> Result<(), CommandError> {
    let mut pack = pack.spawn().map_err(CommandError::Spawn)?;
    let mut unpack = match unpack.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = pack.kill();
            let _ = pack.wait();
            return Err(CommandError::Spawn(error));
        }
    };
    let pack_err = drain_tail(pack.stderr.take().expect("piped stderr"));
    let unpack_err = drain_tail(unpack.stderr.take().expect("piped stderr"));
    let mut tar_out = pack.stdout.take().expect("piped stdout");
    let mut sink = unpack.stdin.take().expect("piped stdin");
    let pump = thread::spawn(move || io::copy(&mut tar_out, &mut sink));
    let unpacked = unpack.wait().map_err(CommandError::Spawn)?;
    let _ = pump.join();
    // A receiving side that ended early leaves the sending one writing
    // into a closed pipe, which ends it too.
    let packed = pack.wait().map_err(CommandError::Spawn)?;
    let failure = |code: Option<i32>, stderr: Vec<u8>| CommandError::Failed {
        code,
        stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
    };
    let pack_err = pack_err.join().unwrap_or_default();
    let unpack_err = unpack_err.join().unwrap_or_default();
    // A source that is missing (exit 3) ends the receiving tar with an
    // empty archive's error, so the sending side's own message comes first
    // then. Otherwise a failed receiving side, such as an ssh that could
    // not connect, also ends the sending tar with a broken pipe, so its
    // error comes first.
    if packed.code() == Some(PACK_MISSING) {
        let mut stderr = pack_err;
        if !unpacked.success() && !unpack_err.is_empty() {
            stderr.extend_from_slice(b"\n");
            stderr.extend_from_slice(&unpack_err);
        }
        return Err(failure(packed.code(), stderr));
    }
    if !unpacked.success() {
        return Err(failure(unpacked.code(), unpack_err));
    }
    if !packed.success() {
        return Err(failure(packed.code(), pack_err));
    }
    Ok(())
}

/// How much of a side's stderr [`copy_in`](Environment::copy_in) keeps:
/// the last bytes, which hold the error that ended it.
const STDERR_TAIL: usize = 16 * 1024;

/// Reads `pipe` to its end on a thread and returns its last
/// [`STDERR_TAIL`] bytes.
fn drain_tail(mut pipe: impl io::Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut tail = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    tail.extend_from_slice(&chunk[..n]);
                    if tail.len() > 2 * STDERR_TAIL {
                        tail.drain(..tail.len() - STDERR_TAIL);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if tail.len() > STDERR_TAIL {
            tail.drain(..tail.len() - STDERR_TAIL);
        }
        tail
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_and_files_arrive_with_their_names() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let tree = src.path().join("conf");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("sub/a.txt"), "a").unwrap();
        std::fs::write(tree.join("skip.log"), "x").unwrap();
        std::fs::write(src.path().join("single"), "s").unwrap();
        let dest = dst.path().join("new/dir");
        let dest = dest.to_str().unwrap();
        Environment::Local.copy_in(&tree, dest, &["*.log"]).unwrap();
        Environment::Local
            .copy_in(&src.path().join("single"), dest, &[])
            .unwrap();
        let out = dst.path().join("new/dir");
        assert_eq!(
            std::fs::read_to_string(out.join("conf/sub/a.txt")).unwrap(),
            "a"
        );
        assert!(!out.join("conf/skip.log").exists());
        assert_eq!(std::fs::read_to_string(out.join("single")).unwrap(), "s");
    }

    #[test]
    fn a_failed_target_reports_its_own_error() {
        let src = tempfile::tempdir().unwrap();
        // More than a pipe holds, so the local tar is still writing when
        // the target side gives up.
        std::fs::write(src.path().join("big"), vec![7u8; 1 << 20]).unwrap();
        let blocker = src.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let dest = blocker.join("under-a-file");
        let error = Environment::Local
            .copy_in(&src.path().join("big"), dest.to_str().unwrap(), &[])
            .unwrap_err();
        let CommandError::Failed { code, stderr } = &error else {
            panic!("{error}");
        };
        assert!(code.is_some_and(|code| code != 0), "{error}");
        assert!(stderr.contains("mkdir"), "{error}");
    }

    /// A tar that warns about every one of thousands of files it cannot
    /// read writes more than a pipe holds to stderr. The files are not
    /// empty: bsdtar, the tar of macOS, never opens an empty file, so it
    /// would not notice that it cannot read one.
    #[cfg(unix)]
    #[test]
    fn noisy_tars_do_not_hang() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().is_root() {
            eprintln!("root reads every file; skipped");
            return;
        }
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let tree = src.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        for n in 0..2500 {
            let file = tree.join(format!("unreadable-file-number-{n:05}"));
            std::fs::write(&file, "x").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let error = Environment::Local
            .copy_in(&tree, dst.path().to_str().unwrap(), &[])
            .unwrap_err();
        let CommandError::Failed { stderr, .. } = &error else {
            panic!("{error}");
        };
        assert!(stderr.len() <= STDERR_TAIL, "{}", stderr.len());
        assert!(stderr.contains("unreadable-file-number-"), "{error}");
    }

    #[test]
    fn transfers_copy_between_environments_and_replace_on_request() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let tree = src.path().join("proj");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("sub/a.txt"), "a").unwrap();
        std::fs::write(tree.join("build.log"), "x").unwrap();
        let from = TransferSide {
            env: &Environment::Local,
            base: src.path().to_str(),
        };
        let to = TransferSide {
            env: &Environment::Local,
            base: dst.path().to_str(),
        };
        let options = TransferOptions {
            exclude: vec!["*.log".into()],
            replace: false,
        };
        // Relative on both sides, to each side's base.
        transfer(from, "proj/", to, "out", &options).unwrap();
        let out = dst.path().join("out/proj");
        assert_eq!(std::fs::read_to_string(out.join("sub/a.txt")).unwrap(), "a");
        assert!(!out.join("build.log").exists());
        // A merge keeps files the source no longer has; a replace drops them.
        std::fs::write(out.join("stale"), "old").unwrap();
        transfer(from, "proj", to, "out", &options).unwrap();
        assert!(out.join("stale").exists());
        let replace = TransferOptions {
            replace: true,
            ..options
        };
        transfer(from, "proj", to, "out", &replace).unwrap();
        assert!(!out.join("stale").exists());
        assert!(out.join("sub/a.txt").exists());
        // Absolute paths ignore the base.
        let file = src.path().join("proj/sub/a.txt");
        transfer(
            from,
            file.to_str().unwrap(),
            to,
            "files",
            &TransferOptions::default(),
        )
        .unwrap();
        assert!(dst.path().join("files/a.txt").exists());
    }

    #[test]
    fn transfers_report_a_missing_source_and_refuse_nameless_ones() {
        let dst = tempfile::tempdir().unwrap();
        let side = TransferSide {
            env: &Environment::Local,
            base: dst.path().to_str(),
        };
        let error = transfer(side, "nope", side, "out", &TransferOptions::default()).unwrap_err();
        let CommandError::Failed { code, stderr } = &error else {
            panic!("{error}");
        };
        assert_eq!(*code, Some(PACK_MISSING));
        assert!(stderr.contains("nope: no such file"), "{error}");
        for nameless in ["/", ".", "..", "~", "a/.."] {
            assert!(
                transfer(side, nameless, side, "out", &TransferOptions::default()).is_err(),
                "{nameless}"
            );
        }
        assert_eq!(copied_name("a/b/"), Some("b"));
        assert_eq!(copied_name("~/x"), Some("x"));
    }

    #[test]
    fn missing_sources_fail() {
        let error = Environment::Local
            .copy_in(Path::new("/nonexistent/cmdterm"), "/tmp", &[])
            .unwrap_err();
        assert!(matches!(error, CommandError::Failed { .. }), "{error}");
    }
}
