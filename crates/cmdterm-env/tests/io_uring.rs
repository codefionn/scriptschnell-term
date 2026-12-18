//! io_uring in a bubblewrap sandbox on Linux 7.0 or later: the bridge
//! restricts it, so driver commands and zero-copy receive fail with EACCES
//! while plain submissions, with their flags, still work.

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use std::ffi::{c_int, c_long, c_void};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use cmdterm_env::{Environment, SandboxKind, SandboxPolicy, SandboxTarget};

const CLIENT_VAR: &str = "CMDTERM_TEST_IO_URING";

const SYS_IO_URING_SETUP: c_long = 425;
const SYS_IO_URING_ENTER: c_long = 426;
const SYS_IO_URING_REGISTER: c_long = 427;
const IORING_ENTER_GETEVENTS: u32 = 1;
const IORING_OFF_SQES: i64 = 0x1000_0000;
const IORING_OP_NOP: u8 = 0;
const IORING_OP_READ: u8 = 22;
const IORING_OP_URING_CMD: u8 = 46;
const IOSQE_ASYNC: u8 = 1 << 4;
const IORING_REGISTER_PROBE: u32 = 8;
const IORING_REGISTER_ZCRX_IFQ: u32 = 32;

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
}

#[repr(C)]
#[derive(Default)]
struct Params {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: [u32; 10],
    cq_off: [u32; 10],
}

#[repr(C)]
#[derive(Default)]
struct Sqe {
    opcode: u8,
    flags: u8,
    ioprio: u16,
    fd: i32,
    off: u64,
    addr: u64,
    len: u32,
    op_flags: u32,
    user_data: u64,
    rest: [u64; 3],
}

#[repr(C)]
struct Cqe {
    user_data: u64,
    res: i32,
    flags: u32,
}

/// A ring of four entries, mapped the way every kernel since 5.4 allows.
struct Ring {
    fd: c_int,
    sq: *mut u8,
    params: Params,
    sqes: *mut Sqe,
}

impl Ring {
    fn new() -> Ring {
        let mut params = Params::default();
        // SAFETY: `params` outlives the call.
        let fd = unsafe { syscall(SYS_IO_URING_SETUP, 4 as c_long, &raw mut params) } as c_int;
        assert!(
            fd >= 0,
            "io_uring_setup: {}",
            std::io::Error::last_os_error()
        );
        let sq_len = params.sq_off[6] as usize + 4 * params.sq_entries as usize;
        let cq_len = params.cq_off[5] as usize + size_of::<Cqe>() * params.cq_entries as usize;
        // SAFETY: mappings of the ring the kernel just made, read and
        // written only as the kernel lays them out.
        let (sq, sqes) = unsafe {
            let sq = mmap(std::ptr::null_mut(), sq_len.max(cq_len), 3, 1, fd, 0);
            let sqes = mmap(
                std::ptr::null_mut(),
                size_of::<Sqe>() * params.sq_entries as usize,
                3,
                1,
                fd,
                IORING_OFF_SQES,
            );
            (sq.cast::<u8>(), sqes.cast::<Sqe>())
        };
        Ring {
            fd,
            sq,
            params,
            sqes,
        }
    }

    fn word(&self, offset: u32) -> &AtomicU32 {
        // SAFETY: an aligned u32 inside the ring mapping.
        unsafe { &*self.sq.add(offset as usize).cast::<AtomicU32>() }
    }

    /// Submits one entry and waits for its result.
    fn run(&self, sqe: Sqe) -> i32 {
        let (sq, cq) = (&self.params.sq_off, &self.params.cq_off);
        let tail = self.word(sq[1]).load(Ordering::Acquire);
        let index = tail & self.word(sq[2]).load(Ordering::Relaxed);
        // SAFETY: `index` is below the ring's entries.
        unsafe {
            self.sqes.add(index as usize).write(sqe);
            self.sq
                .add(sq[6] as usize)
                .cast::<u32>()
                .add(index as usize)
                .write(index);
        }
        self.word(sq[1]).store(tail + 1, Ordering::Release);
        // SAFETY: plain integer arguments.
        let entered = unsafe {
            syscall(
                SYS_IO_URING_ENTER,
                self.fd as c_long,
                1 as c_long,
                1 as c_long,
                IORING_ENTER_GETEVENTS as c_long,
                std::ptr::null::<c_void>(),
                0 as c_long,
            )
        };
        assert!(
            entered >= 0,
            "io_uring_enter: {}",
            std::io::Error::last_os_error()
        );
        let head = self.word(cq[0]).load(Ordering::Acquire);
        let at = head & self.word(cq[2]).load(Ordering::Relaxed);
        // SAFETY: the kernel posted the entry at `head`.
        let res = unsafe {
            let cqes = self.sq.add(cq[5] as usize).cast::<Cqe>();
            (*cqes.add(at as usize)).res
        };
        self.word(cq[0]).store(head + 1, Ordering::Release);
        res
    }

    /// `io_uring_register` on this ring; the error number or 0.
    fn register(&self, opcode: u32, arg: *mut c_void, nr_args: u32) -> i32 {
        // SAFETY: `arg` is null or what `opcode` reads, alive across the call.
        let done = unsafe {
            syscall(
                SYS_IO_URING_REGISTER,
                self.fd as c_long,
                opcode as c_long,
                arg,
                nr_args as c_long,
            )
        };
        if done < 0 {
            std::io::Error::last_os_error().raw_os_error().unwrap()
        } else {
            0
        }
    }
}

/// The client the other test runs, inside and outside sandboxes: it tries a
/// few submissions and register calls and prints their results. Run on its
/// own it does nothing.
#[test]
fn client() {
    if std::env::var_os(CLIENT_VAR).is_none() {
        return;
    }
    let ring = Ring::new();
    let zero = std::fs::File::open("/dev/zero").unwrap();
    let mut buffer = [1u8; 8];
    let nop = ring.run(Sqe::default());
    let read = ring.run(Sqe {
        opcode: IORING_OP_READ,
        flags: IOSQE_ASYNC,
        fd: zero.as_raw_fd(),
        addr: buffer.as_mut_ptr() as u64,
        len: 8,
        ..Sqe::default()
    });
    let command = ring.run(Sqe {
        opcode: IORING_OP_URING_CMD,
        fd: zero.as_raw_fd(),
        ..Sqe::default()
    });
    let mut probe = [0u8; 16 + 8 * 256];
    let probed = ring.register(IORING_REGISTER_PROBE, probe.as_mut_ptr().cast(), 256);
    let zcrx = ring.register(IORING_REGISTER_ZCRX_IFQ, std::ptr::null_mut(), 1);
    println!("io_uring: nop {nop} read {read} cmd {command} probe {probed} zcrx {zcrx}");
    assert_eq!(IORING_OP_NOP, 0);
}

/// Runs [`client`] in `env` and returns its line.
fn run_client(env: &Environment) -> String {
    let exe = std::env::current_exe().unwrap();
    let out = env
        .command(exe.as_os_str())
        .args(["--exact", "client", "--nocapture", "--test-threads=1"])
        .var(CLIENT_VAR, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    (stdout.lines())
        .find_map(|line| Some(line.split_once("io_uring: ")?.1))
        .unwrap_or_else(|| {
            panic!(
                "no io_uring line in {stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
        .to_owned()
}

fn sandbox(host_network: bool) -> Environment {
    let mut policy = SandboxPolicy::local(vec![], &[], host_network);
    policy.kind = SandboxKind::Bwrap;
    policy.host_network = host_network;
    Environment::Sandbox(Box::new(SandboxTarget::new(Environment::Local, policy)))
}

#[test]
fn sandboxes_restrict_io_uring_where_the_kernel_can() {
    let works = Environment::Local
        .command("bwrap")
        .args(["--ro-bind", "/", "/", "--unshare-all", "true"])
        .stdout();
    if works.is_err() {
        eprintln!("bwrap cannot create namespaces here; skipped");
        return;
    }
    if !cmdterm_env::io_uring_restrictions() {
        eprintln!("this kernel cannot restrict io_uring (Linux 7.0); skipped");
        return;
    }
    let outside = run_client(&Environment::Local);
    if outside.contains("cmd -13") {
        // This test runs in a sandbox of the app already, which restricted
        // it; the outer restriction stays and nothing here can be compared.
        eprintln!("io_uring is restricted around this test already; skipped");
        return;
    }
    assert!(outside.starts_with("nop 0 read 8 "), "{outside}");
    cmdterm_env::set_proxy_bridge(PathBuf::from(env!(
        "CARGO_BIN_EXE_scriptschnell-term-proxy-bridge"
    )));
    // Without a network the sandbox has no bridge for anything else, with
    // the host's network one scopes it with Landlock too.
    for host_network in [false, true] {
        assert_eq!(
            run_client(&sandbox(host_network)),
            "nop 0 read 8 cmd -13 probe 0 zcrx 13",
            "host_network {host_network}"
        );
    }
}
