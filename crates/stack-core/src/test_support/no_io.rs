//! Run code where the kernel stops it from touching anything outside its own
//! memory, and say what it tried.
//!
//! [`without_io`] runs a closure on a new thread with a seccomp filter that
//! traps every system call that opens, looks up or changes a path, starts a
//! program, or opens a socket ([`TRAPPED`]). A trapped call does not happen:
//! it fails with `EPERM`, and its name is recorded. The closure's own error
//! handling cannot hide a call, since the record is kept by the kernel's
//! trap, not by the code that made it. The filter is on that thread alone,
//! so tests running beside it are untouched.
//!
//! Linux on x86_64 only: the call numbers and the signal frame are that
//! architecture's.

use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::sync::Once;

/// The calls trapped, by their x86_64 numbers, with their names.
pub const TRAPPED: &[(i64, &str)] = &[
    (2, "open"),
    (257, "openat"),
    (437, "openat2"),
    (85, "creat"),
    (4, "stat"),
    (6, "lstat"),
    (262, "newfstatat"),
    (332, "statx"),
    (21, "access"),
    (269, "faccessat"),
    (439, "faccessat2"),
    (89, "readlink"),
    (267, "readlinkat"),
    (80, "chdir"),
    (83, "mkdir"),
    (258, "mkdirat"),
    (87, "unlink"),
    (263, "unlinkat"),
    (82, "rename"),
    (264, "renameat"),
    (316, "renameat2"),
    (59, "execve"),
    (322, "execveat"),
    (57, "fork"),
    (58, "vfork"),
    (56, "clone"),
    (435, "clone3"),
    (41, "socket"),
    (53, "socketpair"),
    (42, "connect"),
];

/// `rt_sigprocmask`, trapped too but neither recorded nor done. A trap
/// raised while SIGSYS is blocked is not delivered: the kernel kills the
/// whole process instead (and `posix_spawn` blocks every signal before it
/// creates the child). So the trapped thread's signal mask never changes;
/// changing it is not I/O, and the call reports success.
const RT_SIGPROCMASK: i64 = 14;

const SEEN_MAX: usize = 32;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
    static SEEN: Cell<[i64; SEEN_MAX]> = const { Cell::new([0; SEEN_MAX]) };
}

/// Where the trapped call's number sits in the signal's `siginfo_t`
/// (`si_syscall`, after the three ints, the padding and `si_call_addr`).
const SI_SYSCALL_OFFSET: usize = 24;

extern "C" fn on_sigsys(_signal: c_int, info: *mut libc::siginfo_t, ctx: *mut c_void) {
    // SAFETY: the kernel hands a SIGSYS handler installed with SA_SIGINFO a
    // valid siginfo_t and ucontext_t for the trapped thread. Only
    // const-initialized thread locals without destructors are touched.
    unsafe {
        let nr = std::ptr::read_unaligned((info as *const u8).add(SI_SYSCALL_OFFSET) as *const i32)
            as i64;
        let uc = &mut *(ctx as *mut libc::ucontext_t);
        if nr == RT_SIGPROCMASK {
            uc.uc_mcontext.gregs[libc::REG_RAX as usize] = 0;
            return;
        }
        let n = COUNT.with(Cell::get);
        if n < SEEN_MAX {
            SEEN.with(|s| {
                let mut all = s.get();
                all[n] = nr;
                s.set(all);
            });
        }
        COUNT.with(|c| c.set(n + 1));
        uc.uc_mcontext.gregs[libc::REG_RAX as usize] = -(libc::EPERM as i64);
    }
}

fn install_handler() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // SAFETY: a zeroed sigaction is a valid value to fill in; the
        // handler is an `extern "C"` function of the SA_SIGINFO shape.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_sigsys;
            sa.sa_sigaction = handler as usize;
            sa.sa_flags = libc::SA_SIGINFO;
            libc::sigemptyset(&mut sa.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGSYS, &sa, std::ptr::null_mut()),
                0,
                "install the SIGSYS handler"
            );
        }
    });
}

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JMP_JEQ_K: u16 = 0x15;
const BPF_RET_K: u16 = 0x06;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_TRAP: u32 = 0x0003_0000;
const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
const SECCOMP_DATA_NR: u32 = 0;
const SECCOMP_DATA_ARCH: u32 = 4;
const PR_SET_NO_NEW_PRIVS: c_int = 38;
const PR_SET_SECCOMP: c_int = 22;
const SECCOMP_MODE_FILTER: libc::c_ulong = 2;

fn op(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

/// Trap [`TRAPPED`] on the calling thread, for the rest of its life.
fn install_filter() {
    let mut prog = vec![
        op(BPF_LD_W_ABS, 0, 0, SECCOMP_DATA_ARCH),
        op(BPF_JMP_JEQ_K, 1, 0, AUDIT_ARCH_X86_64),
        op(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
        op(BPF_LD_W_ABS, 0, 0, SECCOMP_DATA_NR),
    ];
    let numbers: Vec<i64> = TRAPPED
        .iter()
        .map(|(nr, _)| *nr)
        .chain([RT_SIGPROCMASK])
        .collect();
    let n = numbers.len();
    for (i, nr) in numbers.iter().enumerate() {
        // A match jumps past the remaining tests and the allow to the trap.
        let jt = u8::try_from(n - i).expect("fewer than 256 trapped calls");
        prog.push(op(BPF_JMP_JEQ_K, jt, 0, *nr as u32));
    }
    prog.push(op(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW));
    prog.push(op(BPF_RET_K, 0, 0, SECCOMP_RET_TRAP));
    let fprog = libc::sock_fprog {
        len: u16::try_from(prog.len()).expect("a short filter"),
        filter: prog.as_mut_ptr(),
    };
    let (zero, one): (libc::c_ulong, libc::c_ulong) = (0, 1);
    // SAFETY: plain prctl calls on this thread; `fprog` points at `prog`,
    // which outlives the call (the kernel copies the program).
    unsafe {
        assert_eq!(
            libc::prctl(PR_SET_NO_NEW_PRIVS, one, zero, zero, zero),
            0,
            "set no_new_privs"
        );
        assert_eq!(
            libc::prctl(
                PR_SET_SECCOMP,
                SECCOMP_MODE_FILTER,
                &fprog as *const libc::sock_fprog as libc::c_ulong,
            ),
            0,
            "install the seccomp filter"
        );
    }
}

fn name_of(nr: i64) -> String {
    TRAPPED
        .iter()
        .find(|(n, _)| *n == nr)
        .map(|(_, name)| (*name).to_owned())
        .unwrap_or_else(|| format!("system call {nr}"))
}

/// Run `f` on a thread where every call of [`TRAPPED`] is trapped: what it
/// returned, and the names of the calls it tried (empty when it touched
/// nothing outside its memory). A panic in `f` is passed on.
pub fn without_io<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> (T, Vec<String>) {
    install_handler();
    let joined = std::thread::spawn(move || {
        COUNT.with(|c| c.set(0));
        install_filter();
        let out = f();
        let n = COUNT.with(Cell::get);
        let seen = SEEN.with(Cell::get);
        let mut names: Vec<String> = seen[..n.min(SEEN_MAX)]
            .iter()
            .map(|nr| name_of(*nr))
            .collect();
        if n > SEEN_MAX {
            names.push(format!("and {} more", n - SEEN_MAX));
        }
        (out, names)
    })
    .join();
    match joined {
        Ok(v) => v,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The trap is not empty: a file read and a program start are both
    /// recorded, even though the code under it ignores their errors, and
    /// code that only computes records nothing.
    #[test]
    fn the_trap_records_a_file_read_and_a_program_start_and_nothing_else() {
        let ((), calls) = without_io(|| {
            let _ = std::fs::read_to_string("/etc/hostname");
        });
        assert!(
            calls.iter().any(|c| c == "openat" || c == "open"),
            "{calls:?}"
        );
        let ((), calls) = without_io(|| {
            let _ = std::process::Command::new("true").status();
        });
        assert!(!calls.is_empty(), "a program start is trapped");
        let (sum, calls) = without_io(|| (1..=10).map(|n| n * 2).sum::<i32>());
        assert_eq!(sum, 110);
        assert!(calls.is_empty(), "{calls:?}");
    }
}
