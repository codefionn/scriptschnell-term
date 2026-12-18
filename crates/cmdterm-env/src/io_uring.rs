//! io_uring restrictions for bubblewrap sandboxes.
//!
//! io_uring runs reads, writes, socket calls and more from rings of
//! submissions in memory shared with the kernel. The sandbox's namespaces,
//! mounts and Landlock scope hold for these as for the system calls they
//! stand for. A few operations reach further than any sandboxed program
//! needs: `IORING_OP_URING_CMD` hands commands straight to a driver (NVMe
//! passthrough, ublk, FUSE), and zero-copy receive maps a network card's
//! queue into the ring. io_uring is also a large part of the kernel that
//! unprivileged programs reach, and many privilege escalations went through
//! it.
//!
//! Linux 7.0 restricts io_uring per task: `io_uring_register(2)` with fd -1
//! and `IORING_REGISTER_RESTRICTIONS` gives the calling thread an allow-list
//! of submission opcodes, register opcodes and submission flags. Every ring
//! that thread and its descendants create from then on, across fork and
//! exec, carries a copy. The restriction can be neither loosened nor
//! replaced. Denied submissions complete with `EACCES`, and denied register
//! calls fail with it.
//!
//! The proxy bridge restricts itself first thing inside every sandbox
//! (`proxy_bridge_main`), before its first thread, and then becomes the
//! command or starts it. A sandbox on this machine without a bridge of its
//! own, one with no network and no forwarded ports, or one with the host's
//! network where Landlock lacks scopes, gets the bridge for this alone
//! ([`confine_args`]). On a scriptschnell-term-remote server, a VM or an SSH host the
//! bridge there restricts the sandboxes it runs, where it is new enough.
//!
//! The allow-list has every opcode Linux 7.1 knows ([`KNOWN_SQE_OPS`],
//! [`KNOWN_REGISTER_OPS`]) that the running kernel has, except driver
//! passthrough and zero-copy receive. Opcodes of later kernels stay denied
//! until they are added here. A ring created in the sandbox cannot take
//! restrictions of its own, since it already carries the sandbox's.
//!
//! Older kernels start sandboxes as before, with io_uring unrestricted.

use std::ffi::OsString;

use crate::Environment;

/// Submission opcodes up to Linux 7.1's last, `IORING_OP_URING_CMD128`.
#[cfg(any(target_os = "linux", test))]
const KNOWN_SQE_OPS: u8 = 65;
/// `IORING_OP_URING_CMD` and `IORING_OP_URING_CMD128` pass commands to
/// drivers, `IORING_OP_RECV_ZC` receives into a zero-copy queue.
#[cfg(any(target_os = "linux", test))]
const DENIED_SQE_OPS: [u8; 3] = [46, 58, 64];
/// Register opcodes up to Linux 7.1's last, `IORING_REGISTER_BPF_FILTER`.
#[cfg(any(target_os = "linux", test))]
const KNOWN_REGISTER_OPS: u8 = 38;
/// `IORING_REGISTER_ZCRX_IFQ` and `IORING_REGISTER_ZCRX_CTRL` set up
/// zero-copy receive queues.
#[cfg(any(target_os = "linux", test))]
const DENIED_REGISTER_OPS: [u8; 2] = [32, 36];
/// `IOSQE_FIXED_FILE` up to `IOSQE_CQE_SKIP_SUCCESS`.
#[cfg(any(target_os = "linux", test))]
const KNOWN_SQE_FLAGS: u8 = 0x7f;

/// `IORING_RESTRICTION_REGISTER_OP`: allows one register opcode.
#[cfg(any(target_os = "linux", test))]
const ALLOW_REGISTER_OP: u16 = 0;
/// `IORING_RESTRICTION_SQE_OP`: allows one submission opcode.
#[cfg(any(target_os = "linux", test))]
const ALLOW_SQE_OP: u16 = 1;
/// `IORING_RESTRICTION_SQE_FLAGS_ALLOWED`: the submission flags allowed.
#[cfg(any(target_os = "linux", test))]
const ALLOW_SQE_FLAGS: u16 = 2;

/// The entries of a sandbox's restriction, as `(opcode, value)` of
/// `struct io_uring_restriction`, for a kernel with `sqe_ops` submission
/// and `register_ops` register opcodes and the submission flags
/// `sqe_flags`, as `IORING_REGISTER_QUERY` reports them. The kernel
/// refuses the whole list when one entry names an opcode it lacks.
#[cfg(any(target_os = "linux", test))]
fn restrictions(sqe_ops: u32, register_ops: u32, sqe_flags: u64) -> Vec<(u16, u8)> {
    let allowed = |known: u8, kernel: u32, denied: &'static [u8]| {
        let end = u8::try_from(kernel).unwrap_or(u8::MAX).min(known);
        (0..end).filter(move |op| !denied.contains(op))
    };
    let sqe = allowed(KNOWN_SQE_OPS, sqe_ops, &DENIED_SQE_OPS).map(|op| (ALLOW_SQE_OP, op));
    let register = allowed(KNOWN_REGISTER_OPS, register_ops, &DENIED_REGISTER_OPS)
        .map(|op| (ALLOW_REGISTER_OP, op));
    let flags = (ALLOW_SQE_FLAGS, KNOWN_SQE_FLAGS & sqe_flags as u8);
    sqe.chain(register).chain([flags]).collect()
}

/// Whether this machine's kernel can restrict io_uring in sandboxes: Linux
/// 7.0 or later, with io_uring built in. Also true when this process is
/// restricted already, as inside another sandbox.
pub fn io_uring_restrictions() -> bool {
    #[cfg(target_os = "linux")]
    {
        static SUPPORT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SUPPORT.get_or_init(|| !matches!(sys::support(), sys::Support::No))
    }
    #[cfg(not(target_os = "linux"))]
    false
}

/// What goes before the command of a bubblewrap sandbox on `host` that
/// starts no bridge otherwise, so the bridge restricts its io_uring: this
/// machine's bridge, where this kernel can. `None` on other machines,
/// whose bridges come only where they have other work, and where the bridge
/// is only a guess at `PATH`, as in test binaries.
pub(crate) fn confine_args(host: &Environment) -> Option<Vec<OsString>> {
    if !matches!(host, Environment::Local) || !io_uring_restrictions() {
        return None;
    }
    let mut args = crate::proxy::known_proxy_bridge()?.to_vec();
    args.push("--".into());
    Some(args)
}

/// Restricts io_uring for the calling thread and all it starts from now on,
/// see the module documentation. `Ok(false)` where the kernel cannot, and
/// where an outer sandbox restricted this process already, whose
/// restriction then stays. Sets no_new_privs, as the kernel asks of an
/// unprivileged caller.
#[cfg(unix)]
pub(crate) fn confine() -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        sys::confine()
    }
    #[cfg(not(target_os = "linux"))]
    Ok(false)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod sys {
    use std::ffi::{c_int, c_long, c_uint, c_ulong, c_void};
    use std::io;

    // `io_uring_register` has this number on every architecture but Alpha
    // and MIPS. There the call fails with ENOSYS, which reads as no io_uring.
    const SYS_IO_URING_REGISTER: c_long = 427;
    const IORING_REGISTER_RESTRICTIONS: c_uint = 11;
    const IORING_REGISTER_QUERY: c_uint = 35;
    const IO_URING_QUERY_OPCODES: u32 = 0;
    const PR_SET_NO_NEW_PRIVS: c_int = 38;
    const EPERM: i32 = 1;
    const EACCES: i32 = 13;
    const EFAULT: i32 = 14;
    /// Room for every entry [`super::restrictions`] makes, with some to
    /// spare.
    const MAX_ENTRIES: usize = 128;

    /// `struct io_uring_restriction`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Restriction {
        opcode: u16,
        value: u8,
        resv: u8,
        resv2: [u32; 3],
    }

    /// `struct io_uring_task_restriction` with room for its entries.
    #[repr(C)]
    struct TaskRestriction {
        flags: u16,
        nr_res: u16,
        resv: [u32; 3],
        restrictions: [Restriction; MAX_ENTRIES],
    }

    /// `struct io_uring_query_hdr`.
    #[repr(C)]
    #[derive(Default)]
    struct QueryHeader {
        next_entry: u64,
        query_data: u64,
        query_op: u32,
        size: u32,
        result: i32,
        resv: [u32; 3],
    }

    /// `struct io_uring_query_opcode`.
    #[repr(C)]
    #[derive(Default)]
    struct QueryOpcodes {
        nr_request_opcodes: u32,
        nr_register_opcodes: u32,
        feature_flags: u64,
        ring_setup_flags: u64,
        enter_flags: u64,
        sqe_flags: u64,
        nr_query_opcodes: u32,
        pad: u32,
    }

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
        fn prctl(option: c_int, ...) -> c_int;
    }

    /// `io_uring_register` without a ring (fd -1).
    fn register(opcode: c_uint, arg: *mut c_void, nr_args: c_uint) -> io::Result<()> {
        // SAFETY: fd -1 names no ring, and `arg` is null or points to what
        // `opcode` reads and writes, alive across the call.
        let done = unsafe {
            syscall(
                SYS_IO_URING_REGISTER,
                -1 as c_long,
                opcode as c_long,
                arg,
                nr_args as c_long,
            )
        };
        if done < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) enum Support {
        Yes,
        /// This process carries a task restriction already.
        Restricted,
        No,
    }

    /// Asks for a task restriction without one to read. A kernel that has
    /// them fails to read it (EFAULT), or refuses before that because the
    /// caller lacks no_new_privs (EACCES) or is restricted already (EPERM).
    /// Older kernels do not know the call (EINVAL, or EBADF before Linux
    /// 6.13), and without io_uring there is no call (ENOSYS).
    pub(super) fn support() -> Support {
        let asked = register(IORING_REGISTER_RESTRICTIONS, std::ptr::null_mut(), 1);
        match asked.map_err(|error| error.raw_os_error()) {
            Err(Some(EPERM)) => Support::Restricted,
            Ok(()) | Err(Some(EFAULT | EACCES)) => Support::Yes,
            Err(_) => Support::No,
        }
    }

    /// How many submission and register opcodes this kernel has, and its
    /// submission flags.
    fn opcodes() -> io::Result<QueryOpcodes> {
        let mut opcodes = QueryOpcodes::default();
        let mut header = QueryHeader {
            query_data: (&raw mut opcodes) as u64,
            query_op: IO_URING_QUERY_OPCODES,
            size: size_of::<QueryOpcodes>() as u32,
            ..QueryHeader::default()
        };
        register(IORING_REGISTER_QUERY, (&raw mut header).cast(), 0)?;
        if header.result < 0 {
            return Err(io::Error::from_raw_os_error(-header.result));
        }
        Ok(opcodes)
    }

    pub(super) fn confine() -> io::Result<bool> {
        match support() {
            Support::Yes => {}
            Support::Restricted | Support::No => return Ok(false),
        }
        // bwrap sets it already. Without it an unprivileged process may not
        // restrict itself.
        // SAFETY: plain integer arguments.
        if unsafe {
            prctl(
                PR_SET_NO_NEW_PRIVS,
                1 as c_ulong,
                0 as c_ulong,
                0 as c_ulong,
                0 as c_ulong,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let kernel = opcodes()?;
        let entries = super::restrictions(
            kernel.nr_request_opcodes,
            kernel.nr_register_opcodes,
            kernel.sqe_flags,
        );
        let mut task = Box::new(TaskRestriction {
            flags: 0,
            nr_res: entries.len() as u16,
            resv: [0; 3],
            restrictions: [Restriction::default(); MAX_ENTRIES],
        });
        for (slot, &(opcode, value)) in task.restrictions.iter_mut().zip(&entries) {
            *slot = Restriction {
                opcode,
                value,
                ..Restriction::default()
            };
        }
        register(IORING_REGISTER_RESTRICTIONS, (&raw mut *task).cast(), 1)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(entries: &[(u16, u8)], kind: u16) -> Vec<u8> {
        (entries.iter())
            .filter(|(opcode, _)| *opcode == kind)
            .map(|(_, value)| *value)
            .collect()
    }

    #[test]
    fn sandboxes_may_use_what_the_kernel_has_but_driver_commands_and_zero_copy_receive() {
        let entries = restrictions(65, 38, 0x7f);
        let sqe = of(&entries, ALLOW_SQE_OP);
        assert_eq!(sqe.len(), 62);
        // NOP (0), reads (22), writes (23), sockets (45) and futexes (51)
        // pass.
        assert!([0, 22, 23, 45, 51].iter().all(|op| sqe.contains(op)));
        assert!(DENIED_SQE_OPS.iter().all(|op| !sqe.contains(op)));
        let register = of(&entries, ALLOW_REGISTER_OP);
        assert_eq!(register.len(), 36);
        // Buffers (0), files (2), probes (8) and queries (35) pass.
        assert!([0, 2, 8, 35].iter().all(|op| register.contains(op)));
        assert!(DENIED_REGISTER_OPS.iter().all(|op| !register.contains(op)));
        assert_eq!(of(&entries, ALLOW_SQE_FLAGS), [0x7f]);
        // The kernel takes at most 4 + 38 + 65 entries, and `sys` has room
        // for 128.
        assert!(entries.len() <= 107);
    }

    #[test]
    fn opcodes_the_kernel_lacks_or_does_not_know_yet_stay_out() {
        // An older kernel's list ends where its opcodes do.
        let older = restrictions(60, 30, 0x3f);
        assert_eq!(of(&older, ALLOW_SQE_OP).iter().max(), Some(&59));
        assert_eq!(of(&older, ALLOW_REGISTER_OP).iter().max(), Some(&29));
        assert_eq!(of(&older, ALLOW_SQE_FLAGS), [0x3f]);
        // A later kernel's new opcodes and flags stay denied.
        let later = restrictions(90, 50, 0xff);
        assert_eq!(of(&later, ALLOW_SQE_OP).iter().max(), Some(&63));
        assert_eq!(of(&later, ALLOW_REGISTER_OP).iter().max(), Some(&37));
        assert_eq!(of(&later, ALLOW_SQE_FLAGS), [KNOWN_SQE_FLAGS]);
    }
}
