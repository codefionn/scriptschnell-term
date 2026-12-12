//! One running app per set of directories. A later start with the same
//! directories hands its locations to the running app, which opens them and
//! raises its window, and ends. Two apps on one `state.json` would overwrite
//! each other's projects and layouts, and run every extension twice.
//!
//! SchnellUI's `claim_instance` does the locking: a lock file and a socket
//! in `$XDG_RUNTIME_DIR` (the per-user `$TMPDIR` on macOS), a named pipe on
//! Windows. The lock goes with the process, also when it crashes.

use std::path::Path;

use cmdterm_env::AppDirs;
use schnellui::platform::{InstanceClaim, InstanceError, InstanceServer, claim_instance};

use crate::workspace::Workspace;

/// What a start asks the running app to open, as the command line gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Open {
    Project(String),
    Temporary(String),
    Global(String),
}

impl Open {
    /// The parts of a start's command line that open something.
    pub fn from_cli(locations: &[String], temporary: bool, global: Option<&str>) -> Vec<Self> {
        let mut opens: Vec<Self> = (locations.iter())
            .map(|location| {
                let location = absolute(location);
                if temporary {
                    Self::Temporary(location)
                } else {
                    Self::Project(location)
                }
            })
            .collect();
        if let Some(location) = global {
            opens.push(Self::Global(absolute(location)));
        }
        opens
    }

    /// One part of the message: the kind, a colon, the location.
    fn encode(&self) -> String {
        match self {
            Self::Project(location) => format!("project:{location}"),
            Self::Temporary(location) => format!("temporary:{location}"),
            Self::Global(location) => format!("global:{location}"),
        }
    }

    fn decode(part: &str) -> Option<Self> {
        let (kind, location) = part.split_once(':')?;
        let location = location.to_owned();
        match kind {
            "project" => Some(Self::Project(location)),
            "temporary" => Some(Self::Temporary(location)),
            "global" => Some(Self::Global(location)),
            _ => None,
        }
    }

    pub fn apply(&self, ws: &Workspace) {
        match self {
            Self::Project(location) => ws.add_project(location),
            Self::Temporary(location) => ws.add_temporary_project(location),
            Self::Global(location) => ws.open_global_session(location),
        }
    }
}

/// A relative path that exists here, made absolute: the running app has
/// another working directory. Anything else, such as `host:/path` or
/// `~/src`, goes as it is.
fn absolute(location: &str) -> String {
    let path = Path::new(location);
    if location.is_empty() || location.starts_with('~') || path.is_absolute() || !path.exists() {
        return location.to_owned();
    }
    std::path::absolute(path)
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .unwrap_or_else(|| location.to_owned())
}

/// The instance name for `dirs`: one per state directory, where
/// `state.json` lives, so a scratch `--config-dir` runs beside the
/// user's app. FNV-1a, because the name has to be the same in every build.
pub fn name(dirs: &AppDirs) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in dirs.state.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("scriptschnell-term-{hash:016x}")
}

/// Whether this start runs the app.
pub enum Start {
    /// It does, and serves later starts while it runs. `None` where the
    /// system has no channel for it.
    Primary(Option<InstanceServer>),
    /// Another app runs on these directories and took `opens`.
    Handed,
}

/// Becomes the app for `dirs`, or hands `opens` to the one running.
///
/// # Errors
///
/// When an app runs on `dirs` but did not take the message.
pub fn claim(dirs: &AppDirs, opens: &[Open]) -> Result<Start, String> {
    let name = name(dirs);
    let message: Vec<String> = opens.iter().map(Open::encode).collect();
    // The running app may be quitting: then the next claim is this one's.
    let mut last = None;
    for _ in 0..2 {
        match claim_instance(&name) {
            Ok(InstanceClaim::Primary(server)) => return Ok(Start::Primary(Some(server))),
            Ok(InstanceClaim::Secondary(client)) => match client.send(&message) {
                Ok(()) => return Ok(Start::Handed),
                Err(error @ InstanceError::Io(_)) => last = Some(error),
                Err(error) => return Err(not_handed(&error)),
            },
            Err(InstanceError::Unsupported) => return Ok(Start::Primary(None)),
            Err(error) => {
                crate::logs::error_and_print(
                    "app",
                    format!("cannot tell whether the app already runs: {error}"),
                );
                return Ok(Start::Primary(None));
            }
        }
    }
    Err(not_handed(&last.unwrap_or(InstanceError::NoAnswer)))
}

fn not_handed(error: &InstanceError) -> String {
    format!("already running on these directories, but {error}")
}

/// Opens what a later start handed over and raises the window. Runs on the
/// UI thread.
pub fn receive(ws: &Workspace, message: &[String]) {
    for open in message.iter().filter_map(|part| Open::decode(part)) {
        open.apply(ws);
    }
    ws.request_window(schnellui::WindowRequest::Show);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_go_there_and_back() {
        let opens = vec![
            Open::Project("host:/srv/app".into()),
            Open::Temporary("ssh://me@box:22/src".into()),
            Open::Global(String::new()),
        ];
        let parts: Vec<String> = opens.iter().map(Open::encode).collect();
        let back: Vec<Open> = parts.iter().filter_map(|p| Open::decode(p)).collect();
        assert_eq!(back, opens);
        assert_eq!(Open::decode("nonsense"), None);
        assert_eq!(Open::decode("later:/x"), None);
    }

    #[test]
    fn the_command_line_becomes_opens() {
        let locations = vec!["host:/a".to_owned(), "~/b".to_owned()];
        assert_eq!(
            Open::from_cli(&locations, false, None),
            vec![Open::Project("host:/a".into()), Open::Project("~/b".into())]
        );
        assert_eq!(
            Open::from_cli(&locations[..1], true, Some("")),
            vec![
                Open::Temporary("host:/a".into()),
                Open::Global(String::new())
            ]
        );
    }

    #[test]
    fn relative_paths_that_exist_become_absolute() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(absolute("."), here.to_str().unwrap());
        assert_eq!(absolute("no/such/folder/here"), "no/such/folder/here");
        assert_eq!(absolute("host:/srv"), "host:/srv");
        assert_eq!(absolute("~/src"), "~/src");
    }

    #[test]
    fn names_follow_the_state_directory() {
        let a = AppDirs::under(Path::new("/scratch/a"));
        let b = AppDirs::under(Path::new("/scratch/b"));
        assert_eq!(name(&a), name(&a.clone()));
        assert_ne!(name(&a), name(&b));
        assert!(name(&a).len() <= 64);
        assert!(
            name(&a)
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        );
    }
}
