//! Lets a sandbox on this machine play sound: [`pass_audio`] gives a
//! [`SandboxPolicy`] the sockets of the user's sound server, for the
//! `sandbox.sound` setting.
//!
//! bubblewrap hides `XDG_RUNTIME_DIR`, which holds the PipeWire socket
//! (`pipewire-0`) and PulseAudio's (`pulse/native`, which PipeWire's
//! `pipewire-pulse` serves too). With [`SandboxPolicy::sockets`] those two
//! show through at their own place, and the rest of the runtime directory
//! stays hidden, PipeWire's `pipewire-0-manager` among it. The sound
//! card's device nodes in `/dev/snd` stay out, so programs that skip the
//! sound server and open ALSA's hardware devices find none.
//!
//! Seatbelt does not keep a sandbox from Core Audio, so macOS needs
//! nothing here.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::SandboxPolicy;

/// Lets sandboxes of `policy` play sound through this machine's PipeWire
/// or PulseAudio server, see [`audio_sockets`]. Sockets that do not exist
/// are left out.
pub fn pass_audio(policy: &mut SandboxPolicy) {
    policy.sockets.extend(audio_sockets());
}

/// The sockets of this machine's sound servers that [`pass_audio`] passes.
pub fn audio_sockets() -> Vec<PathBuf> {
    sound_sockets(&|name| std::env::var_os(name))
}

fn sound_sockets(var: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let var = |name: &str| var(name).filter(|value| !value.is_empty());
    let runtime = var("XDG_RUNTIME_DIR").map(PathBuf::from);
    let mut sockets = Vec::new();
    // PipeWire: `PIPEWIRE_REMOTE` is a socket name in its runtime
    // directory, or an absolute path, `pipewire-0` by default.
    let remote = var("PIPEWIRE_REMOTE").map_or_else(|| PathBuf::from("pipewire-0"), PathBuf::from);
    if remote.is_absolute() {
        sockets.push(remote);
    } else if let Some(dir) = var("PIPEWIRE_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| runtime.clone())
    {
        sockets.push(dir.join(remote));
    }
    // PulseAudio: the first local server of `PULSE_SERVER`, a list such as
    // `unix:/run/user/1000/pulse/native tcp:box`, else `native` in
    // `PULSE_RUNTIME_PATH` or `$XDG_RUNTIME_DIR/pulse`. A server on
    // another host is left out.
    if let Some(servers) = var("PULSE_SERVER") {
        let servers = servers.to_string_lossy().into_owned();
        sockets.extend(
            (servers.split_whitespace())
                .filter_map(|server| server.strip_prefix("unix:").or(Some(server)))
                .map(PathBuf::from)
                .find(|path| path.is_absolute()),
        );
    } else if let Some(dir) = var("PULSE_RUNTIME_PATH")
        .map(PathBuf::from)
        .or_else(|| runtime.map(|dir| dir.join("pulse")))
    {
        sockets.push(dir.join("native"));
    }
    sockets
}

// Unix paths: Windows reads `/tmp/pw.sock` as relative.
#[cfg(all(test, unix))]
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
    fn the_sound_servers_live_in_the_runtime_directory() {
        let sockets = sound_sockets(&vars(&[("XDG_RUNTIME_DIR", "/run/user/1000")]));
        assert_eq!(
            sockets,
            [
                PathBuf::from("/run/user/1000/pipewire-0"),
                PathBuf::from("/run/user/1000/pulse/native"),
            ]
        );
        // Without a runtime directory there is nothing to find.
        assert!(sound_sockets(&vars(&[])).is_empty());
        assert!(sound_sockets(&vars(&[("XDG_RUNTIME_DIR", "")])).is_empty());
    }

    #[test]
    fn the_servers_variables_move_their_sockets() {
        let sockets = sound_sockets(&vars(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("PIPEWIRE_RUNTIME_DIR", "/srv/pw"),
            ("PIPEWIRE_REMOTE", "pipewire-1"),
            ("PULSE_RUNTIME_PATH", "/srv/pulse"),
        ]));
        assert_eq!(
            sockets,
            [
                PathBuf::from("/srv/pw/pipewire-1"),
                PathBuf::from("/srv/pulse/native"),
            ]
        );
        // An absolute remote, and the first local server of PULSE_SERVER.
        let sockets = sound_sockets(&vars(&[
            ("PIPEWIRE_REMOTE", "/tmp/pw.sock"),
            (
                "PULSE_SERVER",
                "tcp:box:4713 unix:/tmp/pulse.sock /tmp/other",
            ),
        ]));
        assert_eq!(
            sockets,
            [
                PathBuf::from("/tmp/pw.sock"),
                PathBuf::from("/tmp/pulse.sock")
            ]
        );
        // A server on another host only.
        let sockets = sound_sockets(&vars(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("PULSE_SERVER", "tcp:box"),
        ]));
        assert_eq!(sockets, [PathBuf::from("/run/user/1000/pipewire-0")]);
    }
}
