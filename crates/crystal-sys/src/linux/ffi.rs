//! Raw Linux x86_64 kernel syscall ABI and minimal dynamic-linker/libc FFI.
//!
//! Nothing outside `crate::linux` may name these items. All kernel operations
//! invoke `syscall` directly with kernel UAPI layouts so `crystal-sys` does not
//! depend on glibc-specific wrappers or struct layouts across Linux distros.

use std::ffi::{c_char, c_void};
use std::io;

#[cfg(not(target_arch = "x86_64"))]
compile_error!("crystal-sys direct Linux syscalls currently support x86_64");

pub const AT_FDCWD: i32 = -100;
pub const O_RDWR: i32 = 2;
pub const O_NOCTTY: i32 = 0o400;
pub const O_NONBLOCK: i32 = 0o4_000;
pub const O_NOFOLLOW: i32 = 0o400_000;
pub const O_CLOEXEC: i32 = 0o2_000_000;
pub const F_GETFD: i32 = 1;
pub const F_GETFL: i32 = 3;
pub const F_SETFL: i32 = 4;
pub const F_DUPFD_CLOEXEC: i32 = 1030;
pub const MFD_CLOEXEC: u32 = 1;
pub const MFD_ALLOW_SEALING: u32 = 2;
pub const F_ADD_SEALS: i32 = 1033;
pub const F_GET_SEALS: i32 = 1034;
pub const F_SEAL_SEAL: i32 = 1;
pub const F_SEAL_SHRINK: i32 = 2;
pub const F_SEAL_GROW: i32 = 4;
pub const F_SEAL_WRITE: i32 = 8;
pub const ESRCH: i32 = 3;
pub const EINVAL: i32 = 22;
pub const ENOSYS: i32 = 38;
pub const EOPNOTSUPP: i32 = 95;
pub const ENOBUFS: i32 = 105;
pub const RLIMIT_NOFILE: u32 = 7;

/// `struct rlimit64`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rlimit {
    pub cur: u64,
    pub max: u64,
}
pub const SOL_SOCKET: i32 = 1;
pub const SO_ATTACH_FILTER: i32 = 26;

/// One classic BPF instruction (`struct sock_filter`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SockFilter {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// A classic BPF program (`struct sock_fprog`).
#[repr(C)]
pub struct SockFprog {
    pub len: u16,
    pub filter: *const SockFilter,
}
pub const SO_PEERCRED: i32 = 17;
pub const SCM_RIGHTS: i32 = 1;
pub const SCM_CREDENTIALS: i32 = 2;
pub const MSG_CTRUNC: i32 = 8;
pub const MSG_DONTWAIT: i32 = 0x40;
pub const MSG_NOSIGNAL: i32 = 0x4000;
pub const MSG_CMSG_CLOEXEC: i32 = 0x4000_0000;
pub const TIOCSCTTY: usize = 0x540e;
pub const TIOCSWINSZ: usize = 0x5414;
pub const TIOCGPTN: usize = 0x8004_5430;
pub const TIOCSPTLCK: usize = 0x4004_5431;
pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGKILL: i32 = 9;
pub const SIGPIPE: i32 = 13;
pub const SIG_DFL: usize = 0;
pub const WNOHANG: i32 = 1;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_ATTRIB: u32 = 0x04;
pub const IN_Q_OVERFLOW: u32 = 0x4000;
pub const POLLIN: i16 = 0x1;
pub const POLLPRI: i16 = 0x2;
pub const POLLOUT: i16 = 0x4;
pub const POLLERR: i16 = 0x8;
pub const POLLHUP: i16 = 0x10;
pub const EFD_NONBLOCK: i32 = 0o4_000;
pub const EFD_CLOEXEC: i32 = 0o2_000_000;
pub const PROT_READ: i32 = 1;
pub const PROT_WRITE: i32 = 2;
pub const MAP_SHARED: i32 = 1;
pub const MAP_PRIVATE: i32 = 2;
pub const MADV_REMOVE: i32 = 9;
pub const F_SETFD: i32 = 2;
pub const SO_PEERPIDFD: i32 = 77;
pub const EPERM: i32 = 1;
pub const SIG_BLOCK: i32 = 0;
pub const SIG_SETMASK: i32 = 2;
pub const KERNEL_SIGSET_SIZE: usize = std::mem::size_of::<u64>();
pub const SFD_NONBLOCK: i32 = 0o4_000;
pub const SFD_CLOEXEC: i32 = 0o2_000_000;
pub const AF_NETLINK: i32 = 16;
pub const SOCK_DGRAM: i32 = 2;
pub const SOCK_NONBLOCK: i32 = 0o4_000;
pub const SOCK_CLOEXEC: i32 = 0o2_000_000;
pub const NETLINK_ROUTE: i32 = 0;
pub const NETLINK_KOBJECT_UEVENT: i32 = 15;
pub const PR_SET_TIMERSLACK: i32 = 29;
pub const PR_SET_NO_NEW_PRIVS: i32 = 38;
pub const O_WRONLY: i32 = 1;
pub const CLONE_NEWUSER: usize = 0x1000_0000;
pub const CLONE_NEWNET: usize = 0x4000_0000;
pub const RLIMIT_CPU: u32 = 0;
pub const RLIMIT_FSIZE: u32 = 1;
pub const RLIMIT_CORE: u32 = 4;
pub const RLIMIT_AS: u32 = 9;
pub const RTLD_NOW: i32 = 2;
pub const CLOCK_REALTIME: i32 = 0;
pub const CLOCK_MONOTONIC: i32 = 1;

// Linux x86_64 syscall numbers (`asm/unistd_64.h`).
const SYS_WRITE: usize = 1;
const SYS_CLOSE: usize = 3;
const SYS_POLL: usize = 7;
const SYS_MMAP: usize = 9;
const SYS_MUNMAP: usize = 11;
const SYS_RT_SIGACTION: usize = 13;
const SYS_RT_SIGPROCMASK: usize = 14;
const SYS_IOCTL: usize = 16;
const SYS_MADVISE: usize = 28;
const SYS_DUP2: usize = 33;
const SYS_GETPID: usize = 39;
const SYS_SOCKET: usize = 41;
const SYS_SENDMSG: usize = 46;
const SYS_RECVMSG: usize = 47;
const SYS_BIND: usize = 49;
const SYS_SETSOCKOPT: usize = 54;
const SYS_GETSOCKOPT: usize = 55;
const SYS_WAIT4: usize = 61;
const SYS_KILL: usize = 62;
const SYS_UNAME: usize = 63;
const SYS_FCNTL: usize = 72;
const SYS_GETUID: usize = 102;
const SYS_GETGID: usize = 104;
const SYS_SETSID: usize = 112;
const SYS_SETRESUID: usize = 117;
const SYS_SETRESGID: usize = 119;
const SYS_GETGROUPS: usize = 115;
const SYS_SETGROUPS: usize = 116;
const SYS_CHDIR: usize = 80;
const SYS_STATFS: usize = 137;
const SYS_PRCTL: usize = 157;
const SYS_UNSHARE: usize = 272;
const SYS_PRLIMIT64: usize = 302;
const SYS_SCHED_SETAFFINITY: usize = 203;
const SYS_SCHED_GETAFFINITY: usize = 204;
const SYS_CLOCK_GETTIME: usize = 228;
const SYS_INOTIFY_ADD_WATCH: usize = 254;
const SYS_OPENAT: usize = 257;
const SYS_SIGNALFD4: usize = 289;
const SYS_EVENTFD2: usize = 290;
const SYS_PIPE2: usize = 293;
const SYS_INOTIFY_INIT1: usize = 294;
const SYS_PREADV: usize = 295;
const SYS_SYNCFS: usize = 306;
const SYS_RENAMEAT2: usize = 316;
const SYS_GETRANDOM: usize = 318;
const SYS_MEMFD_CREATE: usize = 319;
const SYS_PIDFD_OPEN: usize = 434;
const SYS_PIDFD_SEND_SIGNAL: usize = 424;
const SYS_CLOSE_RANGE: usize = 436;
/// `close_range` marks the descriptors close-on-exec instead of closing them.
pub const CLOSE_RANGE_CLOEXEC: u32 = 1 << 2;

#[repr(C)]
pub struct Iovec {
    pub base: *mut u8,
    pub len: usize,
}

#[repr(C)]
pub struct Msghdr {
    pub name: *mut u8,
    pub namelen: u32,
    pub iov: *mut Iovec,
    pub iovlen: usize,
    pub control: *mut u8,
    pub controllen: usize,
    pub flags: i32,
}

#[repr(C)]
pub struct Cmsghdr {
    pub len: usize,
    pub level: i32,
    pub kind: i32,
}

#[repr(C)]
pub struct Ucred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

#[repr(C)]
pub struct WinSize {
    pub rows: u16,
    pub columns: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

/// Kernel `struct sockaddr_nl`.
#[repr(C)]
pub struct SockaddrNl {
    pub family: u16,
    pub pad: u16,
    pub pid: u32,
    pub groups: u32,
}

/// Kernel `struct sigaction` on Linux x86_64 (`asm/signal.h`).
#[repr(C)]
pub struct KernelSigaction {
    pub sa_handler: usize,
    pub sa_flags: usize,
    pub sa_restorer: usize,
    pub sa_mask: u64,
}

/// Kernel `struct pollfd`.
#[repr(C)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

/// Kernel `cpu_set_t`: 1024 CPU bits (`CPU_SETSIZE`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuSet {
    pub bits: [u64; 16],
}

impl CpuSet {
    pub const fn empty() -> Self {
        Self { bits: [0; 16] }
    }

    pub const fn max_cpus() -> usize {
        16 * 64
    }

    pub fn set(&mut self, cpu: usize) {
        if cpu < Self::max_cpus() {
            self.bits[cpu / 64] |= 1u64 << (cpu % 64);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&word| word == 0)
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::empty();
        for i in 0..16 {
            out.bits[i] = self.bits[i] & other.bits[i];
        }
        out
    }
}

/// POSIX `struct tm` on Linux x86_64 (identical in glibc and musl).
#[repr(C)]
pub struct Tm {
    pub second: i32,
    pub minute: i32,
    pub hour: i32,
    pub day: i32,
    pub month: i32,
    pub year: i32,
    pub weekday: i32,
    pub yearday: i32,
    pub daylight: i32,
    pub offset: i64,
    pub zone: *const c_char,
}

/// Kernel `struct timespec` on Linux x86_64.
#[repr(C)]
pub struct Timespec {
    pub seconds: i64,
    pub nanoseconds: i64,
}

/// Kernel x86_64 `struct statfs` (120 bytes).
#[repr(C)]
pub struct Statfs {
    pub f_type: i64,
    pub f_bsize: i64,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: [i32; 2],
    pub f_namelen: i64,
    pub f_frsize: i64,
    pub f_flags: i64,
    pub f_spare: [i64; 4],
}

/// Kernel `struct new_utsname` (390 bytes).
#[repr(C)]
pub struct UtsName {
    pub sysname: [u8; 65],
    pub nodename: [u8; 65],
    pub release: [u8; 65],
    pub version: [u8; 65],
    pub machine: [u8; 65],
    pub domainname: [u8; 65],
}

// Minimal C runtime symbols that cannot be expressed as raw syscalls:
// - `dlopen`/`dlsym`/`dlclose`: runtime loading of Vulkan, libinput, libudev, PAM.
// - `calloc`/`free`: PAM conversation responses freed by libpam.
// - `localtime_r`/`tzset`: POSIX timezone database resolution.
// - `mallopt` (glibc only): heap mmap threshold tuning.
unsafe extern "C" {
    pub fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    pub fn dlclose(handle: *mut c_void) -> i32;
    pub fn calloc(nmemb: usize, size: usize) -> *mut c_void;
    pub fn free(ptr: *mut c_void);
    pub fn localtime_r(value: *const i64, result: *mut Tm) -> *mut Tm;
    pub fn tzset();
    #[cfg(target_env = "gnu")]
    pub fn mallopt(param: i32, value: i32) -> i32;
    #[cfg(target_env = "gnu")]
    pub fn malloc_trim(pad: usize) -> i32;
}

/// Converts a raw Linux syscall return value into `io::Result<usize>`.
/// Linux encodes `-errno` in `[-4095, -1]`.
#[inline]
pub fn cvt_syscall(ret: isize) -> io::Result<usize> {
    if (-4095..0).contains(&ret) {
        Err(io::Error::from_raw_os_error((-ret) as i32))
    } else {
        Ok(ret as usize)
    }
}

#[inline]
pub fn cvt_i32(ret: isize) -> io::Result<i32> {
    cvt_syscall(ret).map(|v| v as i32)
}

#[inline(always)]
unsafe fn syscall0(nr: usize) -> isize {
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
unsafe fn syscall1(nr: usize, a1: usize) -> isize {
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
unsafe fn syscall2(nr: usize, a1: usize, a2: usize) -> isize {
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
unsafe fn syscall3(nr: usize, a1: usize, a2: usize, a3: usize) -> isize {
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
unsafe fn syscall4(nr: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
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
unsafe fn syscall5(nr: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> isize {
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
unsafe fn syscall6(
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

pub unsafe fn close(fd: i32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_close`.
    cvt_syscall(unsafe { syscall1(SYS_CLOSE, fd as usize) }).map(|_| ())
}

pub unsafe fn openat(dirfd: i32, path: *const c_char, flags: i32, mode: u32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_openat`.
    cvt_i32(unsafe {
        syscall4(
            SYS_OPENAT,
            dirfd as isize as usize,
            path as usize,
            flags as usize,
            mode as usize,
        )
    })
}

pub unsafe fn poll(fds: *mut PollFd, count: usize, timeout_ms: i32) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_poll`.
    cvt_syscall(unsafe { syscall3(SYS_POLL, fds as usize, count, timeout_ms as isize as usize) })
}

pub unsafe fn mmap(
    address: *mut u8,
    length: usize,
    protection: i32,
    flags: i32,
    fd: i32,
    offset: i64,
) -> io::Result<*mut u8> {
    // SAFETY: forwarded to `SYS_mmap`.
    cvt_syscall(unsafe {
        syscall6(
            SYS_MMAP,
            address as usize,
            length,
            protection as usize,
            flags as usize,
            fd as isize as usize,
            offset as usize,
        )
    })
    .map(|addr| addr as *mut u8)
}

pub unsafe fn munmap(address: *mut u8, length: usize) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_munmap`.
    cvt_syscall(unsafe { syscall2(SYS_MUNMAP, address as usize, length) }).map(|_| ())
}

pub unsafe fn preadv(fd: i32, iov: &[Iovec], offset: u64) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_preadv`; the high half of the offset is
    // ignored where a register holds it whole.
    cvt_syscall(unsafe {
        syscall5(
            SYS_PREADV,
            fd as usize,
            iov.as_ptr() as usize,
            iov.len(),
            offset as usize,
            0,
        )
    })
}

pub unsafe fn madvise(address: *mut u8, length: usize, advice: i32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_madvise`.
    cvt_syscall(unsafe { syscall3(SYS_MADVISE, address as usize, length, advice as usize) })
        .map(|_| ())
}

pub unsafe fn rt_sigaction(
    signum: i32,
    act: *const KernelSigaction,
    oldact: *mut KernelSigaction,
) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_rt_sigaction` with the 8-byte kernel sigset.
    cvt_syscall(unsafe {
        syscall4(
            SYS_RT_SIGACTION,
            signum as usize,
            act as usize,
            oldact as usize,
            KERNEL_SIGSET_SIZE,
        )
    })
    .map(|_| ())
}

pub unsafe fn rt_sigprocmask(how: i32, set: *const u64, oldset: *mut u64) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_rt_sigprocmask` with the 8-byte kernel sigset.
    cvt_syscall(unsafe {
        syscall4(
            SYS_RT_SIGPROCMASK,
            how as usize,
            set as usize,
            oldset as usize,
            KERNEL_SIGSET_SIZE,
        )
    })
    .map(|_| ())
}

pub unsafe fn ioctl_raw(fd: i32, request: usize, arg: usize) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_ioctl`.
    cvt_i32(unsafe { syscall3(SYS_IOCTL, fd as usize, request, arg) })
}

pub unsafe fn dup2(old: i32, new: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_dup2`.
    cvt_i32(unsafe { syscall2(SYS_DUP2, old as usize, new as usize) })
}

pub fn getpid() -> i32 {
    // SAFETY: `getpid` takes no arguments and cannot fail.
    unsafe { syscall0(SYS_GETPID) as i32 }
}

pub fn getuid() -> u32 {
    // SAFETY: `getuid` takes no arguments and cannot fail.
    unsafe { syscall0(SYS_GETUID) as u32 }
}

pub fn getgid() -> u32 {
    // SAFETY: `getgid` takes no arguments and cannot fail.
    unsafe { syscall0(SYS_GETGID) as u32 }
}

pub unsafe fn socket(domain: i32, kind: i32, protocol: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_socket`.
    cvt_i32(unsafe {
        syscall3(
            SYS_SOCKET,
            domain as usize,
            kind as usize,
            protocol as usize,
        )
    })
}

pub unsafe fn bind(fd: i32, address: *const SockaddrNl, length: u32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_bind`.
    cvt_syscall(unsafe { syscall3(SYS_BIND, fd as usize, address as usize, length as usize) })
        .map(|_| ())
}

pub unsafe fn sendmsg(fd: i32, message: *const Msghdr, flags: i32) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_sendmsg`.
    cvt_syscall(unsafe { syscall3(SYS_SENDMSG, fd as usize, message as usize, flags as usize) })
}

pub unsafe fn recvmsg(fd: i32, message: *mut Msghdr, flags: i32) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_recvmsg`.
    cvt_syscall(unsafe { syscall3(SYS_RECVMSG, fd as usize, message as usize, flags as usize) })
}

pub unsafe fn setsockopt(
    fd: i32,
    level: i32,
    optname: i32,
    optval: *const c_void,
    optlen: u32,
) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_setsockopt`.
    cvt_syscall(unsafe {
        syscall5(
            SYS_SETSOCKOPT,
            fd as usize,
            level as usize,
            optname as usize,
            optval as usize,
            optlen as usize,
        )
    })
    .map(|_| ())
}

pub unsafe fn getsockopt(
    fd: i32,
    level: i32,
    optname: i32,
    optval: *mut c_void,
    optlen: *mut u32,
) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_getsockopt`.
    cvt_syscall(unsafe {
        syscall5(
            SYS_GETSOCKOPT,
            fd as usize,
            level as usize,
            optname as usize,
            optval as usize,
            optlen as usize,
        )
    })
    .map(|_| ())
}

pub unsafe fn wait4(pid: i32, status: *mut i32, options: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_wait4` with null rusage.
    cvt_i32(unsafe {
        syscall4(
            SYS_WAIT4,
            pid as isize as usize,
            status as usize,
            options as usize,
            0,
        )
    })
}

pub unsafe fn kill(pid: i32, signal: i32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_kill`.
    cvt_syscall(unsafe { syscall2(SYS_KILL, pid as isize as usize, signal as usize) }).map(|_| ())
}

pub unsafe fn uname(buf: *mut UtsName) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_uname`.
    cvt_syscall(unsafe { syscall1(SYS_UNAME, buf as usize) }).map(|_| ())
}

pub unsafe fn fcntl(fd: i32, command: i32, arg: usize) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_fcntl`.
    cvt_i32(unsafe { syscall3(SYS_FCNTL, fd as usize, command as usize, arg) })
}

pub unsafe fn write(fd: i32, bytes: *const u8, len: usize) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_write`.
    cvt_syscall(unsafe { syscall3(SYS_WRITE, fd as usize, bytes as usize, len) })
}

pub unsafe fn unshare(flags: usize) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_unshare`.
    cvt_syscall(unsafe { syscall1(SYS_UNSHARE, flags) }).map(|_| ())
}

pub unsafe fn setsid() -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_setsid`.
    cvt_i32(unsafe { syscall0(SYS_SETSID) })
}

/// Raw `setgroups`: affects only the calling thread, which is all a
/// freshly forked child has.
pub unsafe fn setgroups(groups: &[u32]) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_setgroups` with the slice's length and pointer.
    cvt_syscall(unsafe { syscall2(SYS_SETGROUPS, groups.len(), groups.as_ptr() as usize) })
        .map(|_| ())
}

/// Raw `getgroups`: the calling thread's supplementary groups.
pub fn getgroups() -> io::Result<Vec<u32>> {
    // SAFETY: a zero size only asks for the count.
    let count = cvt_syscall(unsafe { syscall2(SYS_GETGROUPS, 0, 0) })?;
    let mut groups = vec![0u32; count];
    // SAFETY: `groups` holds `count` entries.
    let got = cvt_syscall(unsafe { syscall2(SYS_GETGROUPS, count, groups.as_mut_ptr() as usize) })?;
    groups.truncate(got);
    Ok(groups)
}

pub unsafe fn setresgid(gid: u32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_setresgid` (real, effective, saved).
    cvt_syscall(unsafe { syscall3(SYS_SETRESGID, gid as usize, gid as usize, gid as usize) })
        .map(|_| ())
}

pub unsafe fn setresuid(uid: u32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_setresuid` (real, effective, saved).
    cvt_syscall(unsafe { syscall3(SYS_SETRESUID, uid as usize, uid as usize, uid as usize) })
        .map(|_| ())
}

pub unsafe fn chdir(path: *const c_char) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_chdir`.
    cvt_syscall(unsafe { syscall1(SYS_CHDIR, path as usize) }).map(|_| ())
}

pub unsafe fn statfs(path: *const c_char, buf: *mut Statfs) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_statfs`.
    cvt_syscall(unsafe { syscall2(SYS_STATFS, path as usize, buf as usize) }).map(|_| ())
}

pub unsafe fn prctl(
    option: i32,
    arg2: usize,
    arg3: usize,
    arg4: usize,
    arg5: usize,
) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_prctl`.
    cvt_i32(unsafe { syscall5(SYS_PRCTL, option as usize, arg2, arg3, arg4, arg5) })
}

/// `prlimit64` on the calling process: sets `new` when given, and stores the
/// limit from before in `old` when given.
pub unsafe fn prlimit64(resource: u32, new: *const Rlimit, old: *mut Rlimit) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_prlimit64` for pid 0 (this process).
    cvt_i32(unsafe {
        syscall4(
            SYS_PRLIMIT64,
            0,
            resource as usize,
            new as usize,
            old as usize,
        )
    })
    .map(|_| ())
}

pub unsafe fn sched_getaffinity(
    pid: i32,
    cpusetsize: usize,
    mask: *mut CpuSet,
) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_sched_getaffinity`. Returns bytes written on success.
    cvt_syscall(unsafe {
        syscall3(
            SYS_SCHED_GETAFFINITY,
            pid as usize,
            cpusetsize,
            mask as usize,
        )
    })
}

pub unsafe fn sched_setaffinity(
    pid: i32,
    cpusetsize: usize,
    mask: *const CpuSet,
) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_sched_setaffinity`.
    cvt_syscall(unsafe {
        syscall3(
            SYS_SCHED_SETAFFINITY,
            pid as usize,
            cpusetsize,
            mask as usize,
        )
    })
    .map(|_| ())
}

pub unsafe fn clock_gettime(clock: i32, value: *mut Timespec) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_clock_gettime`.
    cvt_syscall(unsafe { syscall2(SYS_CLOCK_GETTIME, clock as usize, value as usize) }).map(|_| ())
}

pub unsafe fn inotify_init1(flags: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_inotify_init1`.
    cvt_i32(unsafe { syscall1(SYS_INOTIFY_INIT1, flags as usize) })
}

pub unsafe fn inotify_add_watch(fd: i32, path: *const c_char, mask: u32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_inotify_add_watch`.
    cvt_i32(unsafe {
        syscall3(
            SYS_INOTIFY_ADD_WATCH,
            fd as usize,
            path as usize,
            mask as usize,
        )
    })
}

pub unsafe fn signalfd4(fd: i32, mask: *const u64, flags: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_signalfd4` with the 8-byte kernel sigset.
    cvt_i32(unsafe {
        syscall4(
            SYS_SIGNALFD4,
            fd as isize as usize,
            mask as usize,
            KERNEL_SIGSET_SIZE,
            flags as usize,
        )
    })
}

pub unsafe fn eventfd2(initial: u32, flags: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_eventfd2`.
    cvt_i32(unsafe { syscall2(SYS_EVENTFD2, initial as usize, flags as usize) })
}

pub unsafe fn pipe2(descriptors: *mut i32, flags: i32) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_pipe2`.
    cvt_syscall(unsafe { syscall2(SYS_PIPE2, descriptors as usize, flags as usize) }).map(|_| ())
}

pub unsafe fn getrandom(buffer: *mut u8, len: usize, flags: u32) -> io::Result<usize> {
    // SAFETY: forwarded to `SYS_getrandom`.
    cvt_syscall(unsafe { syscall3(SYS_GETRANDOM, buffer as usize, len, flags as usize) })
}

pub fn syncfs(fd: i32) -> io::Result<()> {
    // SAFETY: takes one integer and touches no memory; a bad descriptor
    // fails with EBADF.
    cvt_syscall(unsafe { syscall1(SYS_SYNCFS, fd as usize) }).map(|_| ())
}

pub unsafe fn renameat2(
    old_fd: i32,
    old_path: *const c_char,
    new_fd: i32,
    new_path: *const c_char,
    flags: u32,
) -> io::Result<()> {
    // SAFETY: forwarded to `SYS_renameat2`.
    cvt_syscall(unsafe {
        syscall5(
            SYS_RENAMEAT2,
            old_fd as isize as usize,
            old_path as usize,
            new_fd as isize as usize,
            new_path as usize,
            flags as usize,
        )
    })
    .map(|_| ())
}

pub unsafe fn memfd_create(name: *const c_char, flags: u32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_memfd_create`.
    cvt_i32(unsafe { syscall2(SYS_MEMFD_CREATE, name as usize, flags as usize) })
}

pub unsafe fn pidfd_open(pid: u32, flags: u32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_pidfd_open`.
    cvt_i32(unsafe { syscall2(SYS_PIDFD_OPEN, pid as usize, flags as usize) })
}

/// Linux `_IOC` request encoding for x86_64.
pub const fn ioc(direction: usize, kind: u8, number: u8, size: usize) -> usize {
    (direction << 30) | (size << 16) | ((kind as usize) << 8) | number as usize
}
pub const IOC_WRITE: usize = 1;
pub const IOC_READ: usize = 2;

/// Issues one ioctl whose argument is a pointer to `value`.
///
/// # Safety
///
/// `request` must be one whose argument is a `T`: the kernel reads or writes
/// at most `size_of::<T>()` bytes through the pointer. Any pointer or length
/// the kernel follows inside `value` must address live memory of that
/// length, writable when the request writes through it.
pub unsafe fn ioctl_ptr<T>(fd: i32, request: usize, value: &mut T) -> io::Result<()> {
    // SAFETY: the caller guarantees that `request` takes a `T` and that every
    // pointer inside it is valid; `value` is live and exclusively borrowed.
    unsafe { ioctl_raw(fd, request, std::ptr::from_mut(value) as usize) }.map(|_| ())
}

/// Issues one ioctl whose argument is a plain integer.
///
/// # Safety
///
/// `request` must take its argument by value (or ignore it), never as an
/// address the kernel reads or writes.
pub unsafe fn ioctl_int(fd: i32, request: usize, value: usize) -> io::Result<()> {
    // SAFETY: the caller guarantees the request takes an integer by value.
    unsafe { ioctl_raw(fd, request, value) }.map(|_| ())
}

/// Rounds a control-message length up to `cmsghdr` alignment.
pub const fn cmsg_align(length: usize) -> usize {
    let align = std::mem::size_of::<usize>();
    (length + align - 1) & !(align - 1)
}

/// `close_range(first, last, flags)`.
///
/// # Safety
///
/// Without `CLOSE_RANGE_CLOEXEC` this closes descriptors that `OwnedFd`s
/// elsewhere may still own; with it, it only changes their flags.
pub unsafe fn close_range(first: u32, last: u32, flags: u32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_close_range`; it takes no pointer.
    cvt_i32(unsafe {
        syscall3(
            SYS_CLOSE_RANGE,
            first as usize,
            last as usize,
            flags as usize,
        )
    })
}

/// `pidfd_send_signal(pidfd, signal, NULL, 0)`.
pub unsafe fn pidfd_send_signal(pidfd: i32, signal: i32) -> io::Result<i32> {
    // SAFETY: forwarded to `SYS_pidfd_send_signal` with a null info pointer
    // and no flags.
    cvt_i32(unsafe { syscall4(SYS_PIDFD_SEND_SIGNAL, pidfd as usize, signal as usize, 0, 0) })
}
