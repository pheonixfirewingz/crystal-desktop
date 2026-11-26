//! Raw Linux/glibc x86_64 ABI used by the Linux backend. Nothing outside
//! `crate::linux` may name these items.

use std::ffi::c_char;
use std::io;

pub const O_RDWR: i32 = 2;
pub const O_NOCTTY: i32 = 0o400;
pub const O_NONBLOCK: i32 = 0o4_000;
pub const O_CLOEXEC: i32 = 0o2_000_000;
pub const F_GETFL: i32 = 3;
pub const F_SETFL: i32 = 4;
pub const MFD_CLOEXEC: u32 = 1;
pub const SOL_SOCKET: i32 = 1;
pub const SO_PEERCRED: i32 = 17;
pub const SCM_RIGHTS: i32 = 1;
pub const SCM_CREDENTIALS: i32 = 2;
pub const MSG_CTRUNC: i32 = 8;
pub const MSG_CMSG_CLOEXEC: i32 = 0x4000_0000;
pub const TIOCSCTTY: usize = 0x540e;
pub const TIOCSWINSZ: usize = 0x5414;
pub const SIGHUP: i32 = 1;
pub const WNOHANG: i32 = 1;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_ATTRIB: u32 = 0x04;
pub const POLLIN: i16 = 0x1;
pub const POLLERR: i16 = 0x8;
pub const POLLHUP: i16 = 0x10;
pub const EFD_NONBLOCK: i32 = 0o4_000;
pub const EFD_CLOEXEC: i32 = 0o2_000_000;
pub const PROT_READ: i32 = 1;
pub const PROT_WRITE: i32 = 2;
pub const MAP_SHARED: i32 = 1;
pub const MAP_PRIVATE: i32 = 2;
pub const MADV_REMOVE: i32 = 9;
pub const SYS_PIDFD_OPEN: i64 = 434;
pub const SIG_BLOCK: i32 = 0;
pub const SIG_SETMASK: i32 = 2;
pub const SFD_NONBLOCK: i32 = 0o4_000;
pub const SFD_CLOEXEC: i32 = 0o2_000_000;
pub const AF_NETLINK: i32 = 16;
pub const SOCK_DGRAM: i32 = 2;
pub const SOCK_NONBLOCK: i32 = 0o4_000;
pub const SOCK_CLOEXEC: i32 = 0o2_000_000;
pub const NETLINK_KOBJECT_UEVENT: i32 = 15;
pub const PR_SET_TIMERSLACK: i32 = 29;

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

/// `struct sockaddr_nl`.
#[repr(C)]
pub struct SockaddrNl {
    pub family: u16,
    pub pad: u16,
    pub pid: u32,
    pub groups: u32,
}

#[repr(C)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

/// glibc `sigset_t`: 1024 signal bits.
#[repr(C)]
pub struct SigSet {
    pub bits: [u64; 16],
}

/// glibc `cpu_set_t`: 1024 CPU bits (`CPU_SETSIZE`).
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

pub const RTLD_NOW: i32 = 2;
pub const CLOCK_MONOTONIC: i32 = 1;

#[repr(C)]
pub struct Timespec {
    pub seconds: i64,
    pub nanoseconds: i64,
}

/// glibc x86_64 `struct statvfs` (112 bytes).
#[repr(C)]
pub struct Statvfs {
    pub bsize: u64,
    pub frsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub favail: u64,
    pub fsid: u64,
    pub flag: u64,
    pub namemax: u64,
    pub spare: [i32; 6],
}

/// glibc `struct passwd`.
#[repr(C)]
pub struct Passwd {
    pub pw_name: *mut c_char,
    pub pw_passwd: *mut c_char,
    pub pw_uid: u32,
    pub pw_gid: u32,
    pub pw_gecos: *mut c_char,
    pub pw_dir: *mut c_char,
    pub pw_shell: *mut c_char,
}

unsafe extern "C" {
    pub fn dlopen(filename: *const c_char, flags: i32) -> *mut std::ffi::c_void;
    pub fn dlsym(handle: *mut std::ffi::c_void, symbol: *const c_char) -> *mut std::ffi::c_void;
    pub fn dlclose(handle: *mut std::ffi::c_void) -> i32;
    pub fn calloc(nmemb: usize, size: usize) -> *mut std::ffi::c_void;
    pub fn free(ptr: *mut std::ffi::c_void);
    pub fn getpwuid_r(
        uid: u32,
        pwd: *mut Passwd,
        buf: *mut c_char,
        buflen: usize,
        result: *mut *mut Passwd,
    ) -> i32;
    pub fn sendmsg(fd: i32, message: *const Msghdr, flags: i32) -> isize;
    pub fn recvmsg(fd: i32, message: *mut Msghdr, flags: i32) -> isize;
    pub fn getsockopt(
        fd: i32,
        level: i32,
        optname: i32,
        optval: *mut std::ffi::c_void,
        optlen: *mut u32,
    ) -> i32;
    pub fn memfd_create(name: *const c_char, flags: u32) -> i32;
    pub fn pipe2(descriptors: *mut i32, flags: i32) -> i32;
    pub fn fcntl(fd: i32, command: i32, ...) -> i32;
    pub fn renameat2(
        old_fd: i32,
        old_path: *const c_char,
        new_fd: i32,
        new_path: *const c_char,
        flags: u32,
    ) -> i32;
    pub fn inotify_init1(flags: i32) -> i32;
    pub fn inotify_add_watch(fd: i32, path: *const c_char, mask: u32) -> i32;
    pub fn getpid() -> i32;
    pub fn getuid() -> u32;
    pub fn mallopt(param: i32, value: i32) -> i32;
    pub fn getgid() -> u32;
    pub fn dup2(old: i32, new: i32) -> i32;
    pub fn posix_openpt(flags: i32) -> i32;
    pub fn grantpt(fd: i32) -> i32;
    pub fn unlockpt(fd: i32) -> i32;
    pub fn ptsname_r(fd: i32, buffer: *mut c_char, length: usize) -> i32;
    pub fn fork() -> i32;
    pub fn setsid() -> i32;
    pub fn open(path: *const c_char, flags: i32, ...) -> i32;
    pub fn ioctl(fd: i32, request: usize, ...) -> i32;
    pub fn close(fd: i32) -> i32;
    pub fn execvp(file: *const c_char, argv: *const *const c_char) -> i32;
    pub fn setenv(name: *const c_char, value: *const c_char, overwrite: i32) -> i32;
    pub fn _exit(status: i32) -> !;
    pub fn kill(pid: i32, signal: i32) -> i32;
    pub fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    pub fn time(value: *mut i64) -> i64;
    pub fn localtime_r(value: *const i64, result: *mut Tm) -> *mut Tm;
    pub fn tzset();
    pub fn clock_gettime(clock: i32, value: *mut Timespec) -> i32;
    pub fn poll(fds: *mut PollFd, count: u64, timeout_ms: i32) -> i32;
    pub fn eventfd(initial: u32, flags: i32) -> i32;
    pub fn mmap(
        address: *mut u8,
        length: usize,
        protection: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8;
    pub fn munmap(address: *mut u8, length: usize) -> i32;
    pub fn madvise(address: *mut u8, length: usize, advice: i32) -> i32;
    pub fn syscall(number: i64, ...) -> i64;
    pub fn sigemptyset(set: *mut SigSet) -> i32;
    pub fn sigaddset(set: *mut SigSet, signal: i32) -> i32;
    pub fn pthread_sigmask(how: i32, set: *const SigSet, old: *mut SigSet) -> i32;
    pub fn signalfd(fd: i32, mask: *const SigSet, flags: i32) -> i32;
    pub fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    pub fn bind(fd: i32, address: *const SockaddrNl, length: u32) -> i32;
    pub fn sched_getaffinity(pid: i32, cpusetsize: usize, mask: *mut CpuSet) -> i32;
    pub fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const CpuSet) -> i32;
    pub fn prctl(option: i32, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
    pub fn statvfs(path: *const c_char, buf: *mut Statvfs) -> i32;
}

/// Converts the conventional negative syscall result into `io::Error`.
pub fn cvt(result: i32) -> io::Result<i32> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// `MAP_FAILED`.
pub const MAP_FAILED: *mut u8 = usize::MAX as *mut u8;

/// Linux `_IOC` request encoding for x86_64.
pub const fn ioc(direction: usize, kind: u8, number: u8, size: usize) -> usize {
    (direction << 30) | (size << 16) | ((kind as usize) << 8) | number as usize
}
pub const IOC_WRITE: usize = 1;
pub const IOC_READ: usize = 2;

/// Issues one ioctl whose argument is a pointer to `value`.
pub fn ioctl_ptr<T>(fd: i32, request: usize, value: &mut T) -> io::Result<()> {
    // SAFETY: `value` is a live, exclusively borrowed object of the type the
    // request encodes; the kernel reads or writes at most its size.
    cvt(unsafe { ioctl(fd, request, std::ptr::from_mut(value)) }).map(|_| ())
}

/// Issues one ioctl whose argument is a plain integer.
pub fn ioctl_int(fd: i32, request: usize, value: usize) -> io::Result<()> {
    // SAFETY: the request takes an integer argument by value.
    cvt(unsafe { ioctl(fd, request, value) }).map(|_| ())
}

/// Rounds a control-message length up to `cmsghdr` alignment.
pub const fn cmsg_align(length: usize) -> usize {
    let align = std::mem::size_of::<usize>();
    (length + align - 1) & !(align - 1)
}
