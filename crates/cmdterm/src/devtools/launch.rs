//! Finding and starting the browser. It always runs on this machine, with a
//! profile of its own in the app's cache directory, never the user's.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use cmdterm_env::Environment;

use crate::devtools::bidi::Bidi;
use crate::devtools::cdp::Cdp;
use crate::devtools::driver::{Driver, Kind, Sink};
use crate::devtools::{Choice, Config};

/// How long Firefox may take to open its WebSocket.
const STARTUP: Duration = Duration::from_secs(30);
/// Lines of the browser's stderr kept for error messages.
const KEPT_LINES: usize = 12;

/// The Chromium browsers in the order `auto` and `chrome` try them: each
/// one's names on `PATH`, then where it installs itself.
#[cfg(not(windows))]
const CHROMES: [Program; 2] = [
    Program {
        names: &[
            "google-chrome-stable",
            "google-chrome",
            "chromium",
            "chromium-browser",
            "chrome",
        ],
        apps: &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ],
    },
    Program {
        names: &["microsoft-edge-stable", "microsoft-edge"],
        apps: &["/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
    },
];
#[cfg(not(windows))]
const FIREFOX: Program = Program {
    names: &["firefox"],
    apps: &["/Applications/Firefox.app/Contents/MacOS/firefox"],
};

/// On Windows, `apps` are relative to the folders programs install into
/// (see [`install_dirs`]), and the names are also looked up under the
/// `App Paths` that installers register.
#[cfg(windows)]
const CHROMES: [Program; 3] = [
    Program {
        names: &["chrome.exe"],
        apps: &[r"Google\Chrome\Application\chrome.exe"],
    },
    Program {
        names: &["chromium.exe"],
        apps: &[r"Chromium\Application\chrome.exe"],
    },
    Program {
        names: &["msedge.exe"],
        apps: &[r"Microsoft\Edge\Application\msedge.exe"],
    },
];
#[cfg(windows)]
const FIREFOX: Program = Program {
    names: &["firefox.exe"],
    apps: &[r"Mozilla Firefox\firefox.exe", r"Firefox\firefox.exe"],
};

/// A browser's executable names and install locations.
struct Program {
    names: &'static [&'static str],
    apps: &'static [&'static str],
}

/// Prefs for the Firefox profile: no first-run pages, no telemetry, no
/// prompts, and WebDriver BiDi only.
const FIREFOX_PREFS: &str = r#"user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("remote.active-protocols", 1);
user_pref("network.proxy.allow_hijacking_localhost", true);
"#;

pub struct Launched {
    pub driver: Arc<dyn Driver>,
    pub child: Child,
}

/// The executable on `PATH` named one of `program`'s names, else the first
/// of its install locations that exists.
fn find(program: &Program) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        for name in program.names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    installed(program)
}

#[cfg(not(windows))]
fn installed(program: &Program) -> Option<PathBuf> {
    program
        .apps
        .iter()
        .map(PathBuf::from)
        .find(|app| app.is_file())
}

#[cfg(windows)]
fn installed(program: &Program) -> Option<PathBuf> {
    program
        .names
        .iter()
        .find_map(|name| cmdterm_env::win32::app_path(name))
        .or_else(|| {
            install_dirs()
                .flat_map(|dir| program.apps.iter().map(move |app| dir.join(app)))
                .find(|app| app.is_file())
        })
}

/// The folders Windows programs install into: the user's own first, as
/// Chrome does without administrator rights, then the machine's.
#[cfg(windows)]
fn install_dirs() -> impl Iterator<Item = PathBuf> {
    [
        "LOCALAPPDATA",
        "ProgramFiles",
        "ProgramW6432",
        "ProgramFiles(x86)",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
}

/// The browser `config` names and its executable.
pub fn resolve(config: &Config) -> Result<(Kind, PathBuf), String> {
    let chrome = || {
        CHROMES
            .iter()
            .find_map(find)
            .map(|path| (Kind::Chrome, path))
    };
    let firefox = || find(&FIREFOX).map(|path| (Kind::Firefox, path));
    if let Some(executable) = &config.executable {
        let kind = match config.browser {
            Choice::Chrome => Kind::Chrome,
            Choice::Firefox => Kind::Firefox,
            Choice::Auto => {
                let name = executable
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if name.contains("firefox") {
                    Kind::Firefox
                } else {
                    Kind::Chrome
                }
            }
        };
        return Ok((kind, executable.clone()));
    }
    let found = match config.browser {
        Choice::Auto => chrome().or_else(firefox),
        Choice::Chrome => chrome(),
        Choice::Firefox => firefox(),
    };
    found.ok_or_else(|| {
        match config.browser {
            Choice::Auto => "found neither Chrome, Chromium, Edge nor Firefox",
            Choice::Chrome => "found neither Chrome, Chromium nor Edge",
            Choice::Firefox => "found no Firefox",
        }
        .to_owned()
            + "; set debug_browser.executable in settings.json"
    })
}

pub fn launch(config: &Config, sink: Arc<Sink>) -> Result<Launched, String> {
    let (kind, executable) = resolve(config)?;
    let profile = config.profile_dir.join(match kind {
        Kind::Chrome => "chrome",
        Kind::Firefox => "firefox",
    });
    std::fs::create_dir_all(&profile)
        .map_err(|e| format!("cannot create {}: {e}", profile.display()))?;
    match kind {
        Kind::Chrome => chrome(&executable, &profile, config.headless, sink),
        Kind::Firefox => firefox(&executable, &profile, config.headless, sink),
    }
}

/// Keeps the last lines of `stderr` in `kept`, and sends every line to
/// `lines` while someone listens. The receiver it returns disconnects once
/// all of `stderr` was read, see [`failed`].
fn drain(
    stderr: impl std::io::Read + Send + 'static,
    kept: Arc<Mutex<Vec<String>>>,
    lines: Option<mpsc::Sender<String>>,
) -> mpsc::Receiver<()> {
    let (done, drained) = mpsc::channel::<()>();
    let _ = std::thread::Builder::new()
        .name("debug-browser-stderr".into())
        .spawn(move || {
            let _done = done;
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if let Some(lines) = &lines {
                    let _ = lines.send(line.clone());
                }
                let mut kept = kept.lock().unwrap_or_else(|p| p.into_inner());
                if kept.len() == KEPT_LINES {
                    kept.remove(0);
                }
                kept.push(line);
            }
        });
    drained
}

/// `what`, with the last lines the browser wrote to stderr. Called after
/// the browser was waited for; waits a little for the rest of its stderr,
/// since the line that says why it failed is often the last one.
fn failed(what: String, kept: &Mutex<Vec<String>>, drained: &mpsc::Receiver<()>) -> String {
    let _ = drained.recv_timeout(std::time::Duration::from_secs(2));
    let kept = kept.lock().unwrap_or_else(|p| p.into_inner());
    if kept.is_empty() {
        what
    } else {
        format!("{what}: {}", kept.join(" | "))
    }
}

/// Starts Chrome with the DevTools protocol on a pipe of its own, see
/// [`spawn_chrome`].
fn chrome(
    executable: &Path,
    profile: &Path,
    headless: bool,
    sink: Arc<Sink>,
) -> Result<Launched, String> {
    let mut args = vec![
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-features=Translate,MediaRouter".to_owned(),
        "--password-store=basic".to_owned(),
        "--use-mock-keychain".to_owned(),
        "--window-size=1280,800".to_owned(),
    ];
    if headless {
        args.push("--headless=new".to_owned());
    }
    let (mut child, input, output) = spawn_chrome(executable, &args)
        .map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
    let kept = Arc::new(Mutex::new(Vec::new()));
    let drained = drain(child.stderr.take().expect("piped"), kept.clone(), None);
    match Cdp::start(input, output, sink) {
        Ok(cdp) => Ok(Launched {
            driver: Arc::new(cdp),
            child,
        }),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(failed(
                format!("Chrome did not answer ({error})"),
                &kept,
                &drained,
            ))
        }
    }
}

/// Chrome reads the DevTools protocol from its fd 3 and writes it to its
/// fd 4. `sh` moves our stdin and stdout pipes there, so no file descriptor
/// juggling is needed here. Returns the child with its stderr piped, and the
/// pipe to Chrome and the pipe from it.
#[cfg(not(windows))]
fn spawn_chrome(
    executable: &Path,
    args: &[String],
) -> std::io::Result<(
    Child,
    impl std::io::Write + Send + 'static,
    impl std::io::Read + Send + 'static,
)> {
    let mut child = Environment::Local
        .command("sh")
        .arg("-c")
        .arg(r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#)
        .arg(executable)
        .arg("--remote-debugging-pipe")
        .args(args)
        .arg("about:blank")
        .to_std()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input = child.stdin.take().expect("piped");
    let output = child.stdout.take().expect("piped");
    Ok((child, input, output))
}

/// Windows has no fd 3 and 4 to hand a child: Chrome inherits two pipe
/// handles instead and finds them in `--remote-debugging-io-pipes`. Like
/// the fds elsewhere, only this process holds the other ends.
#[cfg(windows)]
fn spawn_chrome(
    executable: &Path,
    args: &[String],
) -> std::io::Result<(
    Child,
    impl std::io::Write + Send + 'static,
    impl std::io::Read + Send + 'static,
)> {
    let mut command = Environment::Local
        .command(executable.as_os_str())
        .arg("--remote-debugging-pipe")
        .args(args)
        .to_std();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (child, pipes) =
        cmdterm_env::win32::spawn_with_pipes(&mut command, |command, read, write| {
            command
                .arg(format!("--remote-debugging-io-pipes={read},{write}"))
                .arg("about:blank");
        })?;
    Ok((child, pipes.to_child, pipes.from_child))
}

/// Starts Firefox with WebDriver BiDi on a free loopback port and connects
/// once it printed the address.
fn firefox(
    executable: &Path,
    profile: &Path,
    headless: bool,
    sink: Arc<Sink>,
) -> Result<Launched, String> {
    std::fs::write(profile.join("user.js"), FIREFOX_PREFS)
        .map_err(|e| format!("cannot write the Firefox profile: {e}"))?;
    let mut command = Environment::Local
        .command(executable.as_os_str())
        .arg("--remote-debugging-port=0")
        .arg("--profile")
        .arg(profile)
        .args(["--no-remote", "--new-instance"]);
    if headless {
        command = command.arg("--headless");
    }
    let mut child = command
        .arg("about:blank")
        .to_std()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", executable.display()))?;
    let kept = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = mpsc::channel();
    let drained = drain(child.stderr.take().expect("piped"), kept.clone(), Some(tx));
    let deadline = std::time::Instant::now() + STARTUP;
    let url = loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                if let Some(at) = line.find("WebDriver BiDi listening on ") {
                    let url = line[at + "WebDriver BiDi listening on ".len()..].trim();
                    break url.to_owned();
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(
                    "Firefox opened no WebDriver BiDi port".into(),
                    &kept,
                    &drained,
                ));
            }
        }
    };
    drop(rx);
    match Bidi::connect(&url, sink) {
        Ok(bidi) => Ok(Launched {
            driver: Arc::new(bidi),
            child,
        }),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(failed(
                format!("cannot connect to Firefox ({error})"),
                &kept,
                &drained,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason a browser did not start is its last stderr line, which a
    /// thread reads; the error waits for it instead of racing it.
    #[test]
    fn a_browser_that_does_not_start_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-chrome");
        let config = Config {
            browser: crate::devtools::Choice::Chrome,
            executable: Some(missing),
            headless: true,
            profile_dir: dir.path().join("profiles"),
        };
        for _ in 0..20 {
            let sink = Arc::new(crate::devtools::driver::Sink::new(|| {}));
            let error = launch(&config, sink).err().expect("no browser there");
            assert!(error.contains("no-chrome"), "{error}");
        }
    }
}
