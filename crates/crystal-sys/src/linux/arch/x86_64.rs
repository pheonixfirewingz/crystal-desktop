//! The x86-64 half of the Linux system call ABI: numbers, flag values that
//! differ between architectures, the instruction, and calls newer
//! architectures replaced (`poll`, `dup2`).

use super::{PollFd, cvt_i32, cvt_syscall};
use std::io;

pub const O_NOFOLLOW: i32 = 0o400_000;

// Linux x86_64 syscall numbers (`asm/unistd_64.h`).
pub const SYS_WRITE: usize = 1;
pub const SYS_CLOSE: usize = 3;
const SYS_POLL: usize = 7;
pub const SYS_MMAP: usize = 9;
pub const SYS_MUNMAP: usize = 11;
pub const SYS_RT_SIGACTION: usize = 13;
pub const SYS_RT_SIGPROCMASK: usize = 14;
pub const SYS_IOCTL: usize = 16;
pub const SYS_MADVISE: usize = 28;
const SYS_DUP2: usize = 33;
pub const SYS_GETPID: usize = 39;
pub const SYS_SOCKET: usize = 41;
pub const SYS_SENDMSG: usize = 46;
pub const SYS_RECVMSG: usize = 47;
pub const SYS_BIND: usize = 49;
pub const SYS_SETSOCKOPT: usize = 54;
pub const SYS_GETSOCKOPT: usize = 55;
pub const SYS_WAIT4: usize = 61;
pub const SYS_KILL: usize = 62;
pub const SYS_UNAME: usize = 63;
pub const SYS_FCNTL: usize = 72;
pub const SYS_GETUID: usize = 102;
pub const SYS_GETGID: usize = 104;
pub const SYS_SETSID: usize = 112;
pub const SYS_SETRESUID: usize = 117;
pub const SYS_SETRESGID: usize = 119;
pub const SYS_GETGROUPS: usize = 115;
pub const SYS_SETGROUPS: usize = 116;
pub const SYS_CHDIR: usize = 80;
pub const SYS_STATFS: usize = 137;
pub const SYS_PRCTL: usize = 157;
pub const SYS_UNSHARE: usize = 272;
pub const SYS_PRLIMIT64: usize = 302;
pub const SYS_SCHED_SETAFFINITY: usize = 203;
pub const SYS_SCHED_GETAFFINITY: usize = 204;
pub const SYS_CLOCK_GETTIME: usize = 228;
pub const SYS_INOTIFY_ADD_WATCH: usize = 254;
pub const SYS_OPENAT: usize = 257;
pub const SYS_SIGNALFD4: usize = 289;
pub const SYS_EVENTFD2: usize = 290;
pub const SYS_PIPE2: usize = 293;
pub const SYS_INOTIFY_INIT1: usize = 294;
pub const SYS_PREADV: usize = 295;
pub const SYS_SYNCFS: usize = 306;
pub const SYS_RENAMEAT2: usize = 316;
pub const SYS_GETRANDOM: usize = 318;
pub const SYS_MEMFD_CREATE: usize = 319;
pub const SYS_PIDFD_OPEN: usize = 434;
pub const SYS_PIDFD_SEND_SIGNAL: usize = 424;
pub const SYS_CLOSE_RANGE: usize = 436;

#[inline(always)]
pub unsafe fn syscall0(nr: usize) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall1(nr: usize, a1: usize) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall2(nr: usize, a1: usize, a2: usize) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall3(nr: usize, a1: usize, a2: usize, a3: usize) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall4(nr: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall5(nr: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            in("r8") a5,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall6(
    nr: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    // SAFETY: caller upholds the Linux x86_64 syscall contract for `nr`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            in("r8") a5,
            in("r9") a6,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

pub unsafe fn poll(fds: *mut PollFd, count: usize, timeout_ms: i32) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_poll`.
    cvt_syscall(unsafe { syscall3(SYS_POLL, fds as usize, count, timeout_ms as isize as usize) })
}

pub unsafe fn dup2(old: i32, new: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_dup2`.
    cvt_i32(unsafe { syscall2(SYS_DUP2, old as usize, new as usize) })
}
