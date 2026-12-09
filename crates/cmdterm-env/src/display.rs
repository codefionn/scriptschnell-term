//! Lets a sandbox on this machine open windows: [`pass_display`] gives a
//! [`SandboxPolicy`] the display server and the GPU, for the
//! `sandbox.gui` setting.
//!
//! bubblewrap hides `XDG_RUNTIME_DIR`, which holds the Wayland socket, and
//! gives the sandbox a `/tmp` of its own, without the X11 sockets. With
//! [`SandboxPolicy::sockets`] the Wayland socket and the local X11 display's
//! socket show through, the X authority file through
//! [`SandboxPolicy::readable`], and the GPU's device nodes through
//! [`SandboxPolicy::devices`]. The session bus, audio and the SSH and GPG
//! agents in the runtime directory stay hidden. X11 clients try the abstract
//! socket `@/tmp/.X11-unix/X0` first, which an isolated sandbox or Landlock
//! keeps from them, and then the socket file.
//!
//! Seatbelt lets [`SandboxPolicy::gui`] sandboxes reach the window server,
//! and the Windows launcher runs them on the user's desktop.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::SandboxPolicy;

/// The GPU's device nodes in `/dev`: DRM (Mesa, Intel, AMD, and NVIDIA's
/// open modules), and the nodes of NVIDIA's own driver, found by prefix.
const GPU_DEVICES: &[&str] = &["dri"];
const NVIDIA_PREFIX: &str = "nvidia";

/// Lets sandboxes of `policy` open windows on this machine's display and
/// use its GPU. Sockets, files and devices that do not exist are left out.
pub fn pass_display(policy: &mut SandboxPolicy) {
    let var = |name: &str| std::env::var_os(name);
    let paths = display_paths(&var);
    policy.gui = true;
    policy.sockets.extend(paths.sockets);
    policy.readable.extend(paths.files);
    policy.devices.extend(gpu_devices(Path::new("/dev")));
}

/// What a sandbox needs to reach the display that `var` names.
#[derive(Debug, Default, PartialEq, Eq)]
struct DisplayPaths {
    sockets: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

fn display_paths(var: &dyn Fn(&str) -> Option<OsString>) -> DisplayPaths {
    let mut paths = DisplayPaths::default();
    // Wayland: `WAYLAND_DISPLAY` is a socket name in the runtime directory,
    // or an absolute path.
    if let Some(name) = var("WAYLAND_DISPLAY").filter(|name| !name.is_empty()) {
        let name = PathBuf::from(name);
        let socket = if name.is_absolute() {
            Some(name)
        } else {
            var("XDG_RUNTIME_DIR")
                .filter(|dir| !dir.is_empty())
                .map(|dir| PathBuf::from(dir).join(name))
        };
        paths.sockets.extend(socket);
    }
    // X11, also Xwayland. A display on another host or over TCP, such as
    // `ssh -X`'s `localhost:10`, is left out.
    if let Some(socket) = var("DISPLAY").and_then(|d| x11_socket(&d.to_string_lossy())) {
        paths.sockets.push(socket);
        // The authority file often lies in the hidden runtime directory,
        // such as mutter's `.mutter-Xwaylandauth.*`.
        let authority = var("XAUTHORITY")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".Xauthority")));
        paths
            .files
            .extend(authority.and_then(|p| crate::canonicalize(p).ok()));
    }
    paths
}

/// The socket file of a local X11 display such as `:0`, `:1.0` or
/// `unix:0`. `None` for a display on a host.
fn x11_socket(display: &str) -> Option<PathBuf> {
    let (host, rest) = display.rsplit_once(':')?;
    if !(host.is_empty() || host == "unix") {
        return None;
    }
    let number = rest.split('.').next()?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(PathBuf::from(format!("/tmp/.X11-unix/X{number}")))
}

/// The GPU device nodes in `dev` that exist, sorted.
fn gpu_devices(dev: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = (GPU_DEVICES.iter())
        .map(|name| dev.join(name))
        .filter(|path| path.exists())
        .collect();
    if let Ok(entries) = std::fs::read_dir(dev) {
        let mut nvidia: Vec<PathBuf> = (entries.flatten())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(NVIDIA_PREFIX)
            })
            .map(|entry| entry.path())
            .collect();
        nvidia.sort();
        found.extend(nvidia);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let list: Vec<(String, String)> = (list.iter())
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            (list.iter())
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into())
        }
    }

    #[test]
    fn local_x11_displays_name_their_socket_file() {
        let socket = |n: &str| Some(PathBuf::from(format!("/tmp/.X11-unix/X{n}")));
        assert_eq!(x11_socket(":0"), socket("0"));
        assert_eq!(x11_socket(":12.0"), socket("12"));
        assert_eq!(x11_socket("unix:1"), socket("1"));
        for remote in ["localhost:10.0", "box:0", ":", ":x", "", "0"] {
            assert_eq!(x11_socket(remote), None, "{remote}");
        }
    }

    #[test]
    fn the_wayland_socket_lies_in_the_runtime_directory_unless_absolute() {
        let paths = display_paths(&vars(&[
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]));
        assert_eq!(paths.sockets, [PathBuf::from("/run/user/1000/wayland-1")]);
        assert!(paths.files.is_empty());
        // Absolute on Windows too, where `/srv/wl.sock` has no drive.
        let socket = std::env::temp_dir().join("wl.sock");
        let paths = display_paths(&vars(&[("WAYLAND_DISPLAY", &socket.to_string_lossy())]));
        assert_eq!(paths.sockets, [socket]);
        // A relative name without a runtime directory names no socket.
        let paths = display_paths(&vars(&[("WAYLAND_DISPLAY", "wayland-0")]));
        assert!(paths.sockets.is_empty());
    }

    #[test]
    fn x11_brings_its_existing_authority_file() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("xauth");
        std::fs::write(&auth, b"").unwrap();
        let auth_text = auth.to_string_lossy().into_owned();
        let paths = display_paths(&vars(&[("DISPLAY", ":0"), ("XAUTHORITY", &auth_text)]));
        assert_eq!(paths.sockets, [PathBuf::from("/tmp/.X11-unix/X0")]);
        assert_eq!(paths.files, [crate::canonicalize(&auth).unwrap()]);
        // No authority file, and no X11 display: nothing.
        let home = dir.path().join("home").to_string_lossy().into_owned();
        let paths = display_paths(&vars(&[("DISPLAY", ":0"), ("HOME", &home)]));
        assert!(paths.files.is_empty());
        assert_eq!(display_paths(&vars(&[])), DisplayPaths::default());
    }

    #[test]
    fn gpu_devices_are_the_dri_directory_and_nvidia_nodes() {
        let dev = tempfile::tempdir().unwrap();
        assert!(gpu_devices(dev.path()).is_empty());
        std::fs::create_dir(dev.path().join("dri")).unwrap();
        for name in ["nvidiactl", "nvidia0", "null", "nvme0"] {
            std::fs::write(dev.path().join(name), b"").unwrap();
        }
        assert_eq!(
            gpu_devices(dev.path()),
            [
                dev.path().join("dri"),
                dev.path().join("nvidia0"),
                dev.path().join("nvidiactl"),
            ]
        );
    }
}
