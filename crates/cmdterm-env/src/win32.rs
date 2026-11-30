//! Windows helpers for programs the app starts outside a PTY: pipes a child
//! inherits beyond its standard handles, and the install paths Windows
//! registers for programs.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};

/// The parent's ends of the pipes of [`spawn_with_pipes`].
pub struct ChildPipes {
    /// What the child reads.
    pub to_child: File,
    /// What the child writes.
    pub from_child: File,
}

/// A pipe as (read end, write end), neither inheritable.
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write): (HANDLE, HANDLE) = (null_mut(), null_mut());
    // SAFETY: both out pointers are valid, no security attributes means the
    // handles are not inheritable.
    if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreatePipe` succeeded, so both are open handles we own.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

fn set_inheritable(handle: &OwnedHandle) -> io::Result<()> {
    // SAFETY: `handle` is open for the duration of the call.
    let done = unsafe {
        SetHandleInformation(
            handle.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Spawns `command` with two pipes it inherits besides its standard
/// handles: one it reads and one it writes. `name` gets their handle values,
/// which are the same in the child, as (read, write) and adds the arguments
/// that tell the child about them, such as Chrome's
/// `--remote-debugging-io-pipes=READ,WRITE`.
///
/// The child's ends are inheritable only while `command` spawns, and the
/// parent closes them right after, so the child holds the only copies. A
/// process another thread starts in that moment with handle inheritance on
/// could get copies too; the app's PTYs and sandboxes start theirs without.
pub fn spawn_with_pipes(
    command: &mut Command,
    name: impl FnOnce(&mut Command, usize, usize),
) -> io::Result<(Child, ChildPipes)> {
    let (child_read, to_child) = pipe()?;
    let (from_child, child_write) = pipe()?;
    set_inheritable(&child_read)?;
    set_inheritable(&child_write)?;
    name(
        command,
        child_read.as_raw_handle() as usize,
        child_write.as_raw_handle() as usize,
    );
    // `Command::spawn` creates the process with handle inheritance on.
    let child = command.spawn();
    drop((child_read, child_write));
    Ok((
        child?,
        ChildPipes {
            to_child: File::from(to_child),
            from_child: File::from(from_child),
        },
    ))
}

/// The path Windows registers for `exe` (such as `chrome.exe`) under
/// `App Paths`, for the user and then for the machine. Installers write it,
/// also for installs outside the usual folders.
pub fn app_path(exe: &str) -> Option<PathBuf> {
    let key: Vec<u16> = OsStr::new(&format!(
        r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}"
    ))
    .encode_wide()
    .chain([0])
    .collect();
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|root| default_value(root, &key))
        .map(|value| PathBuf::from(value.trim_matches('"')))
        .filter(|path| path.is_file())
}

/// The default value of `key` under `root`, as a string.
fn default_value(root: HKEY, key: &[u16]) -> Option<String> {
    let mut size = 0u32;
    // SAFETY: `key` is NUL-terminated; a null value name reads the default
    // value and a null buffer asks only for its size in bytes.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    // SAFETY: `buffer` holds `size` bytes.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(
        std::ffi::OsString::from_wide(&buffer[..end])
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    /// The child finds both pipes under the handle values it was told,
    /// and they reach the parent's ends.
    #[test]
    fn a_child_reads_and_writes_the_pipes_it_was_named() {
        // PowerShell copies what it reads on the first handle to the second.
        let script = "param($r, $w); \
            $in = New-Object System.IO.FileStream((New-Object Microsoft.Win32.SafeHandles.SafeFileHandle([IntPtr][long]$r, $true)), 'Read'); \
            $out = New-Object System.IO.FileStream((New-Object Microsoft.Win32.SafeHandles.SafeFileHandle([IntPtr][long]$w, $true)), 'Write'); \
            $buf = New-Object byte[] 5; $n = $in.Read($buf, 0, 5); $out.Write($buf, 0, $n); $out.Flush()";
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command"]);
        let (mut child, mut pipes) = spawn_with_pipes(&mut command, |command, read, write| {
            command.arg(format!("& {{ {script} }} {read} {write}"));
        })
        .unwrap();
        pipes.to_child.write_all(b"hello").unwrap();
        drop(pipes.to_child);
        let mut echoed = Vec::new();
        pipes.from_child.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, b"hello");
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn a_program_without_an_app_path_has_none() {
        assert_eq!(app_path("cmdterm-no-such-program.exe"), None);
    }
}
