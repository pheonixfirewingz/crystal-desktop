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
pub const SCM_RIGHTS: i32 = 1;
pub const SCM_CREDENTIALS: i32 = 2;
pub const MSG_CTRUNC: i32 = 8;
pub const TIOCSCTTY: usize = 0x540e;
pub const TIOCSWINSZ: usize = 0x5414;
pub const SIGHUP: i32 = 1;
pub const WNOHANG: i32 = 1;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;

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

unsafe extern "C" {
    pub fn sendmsg(fd: i32, message: *const Msghdr, flags: i32) -> isize;
    pub fn recvmsg(fd: i32, message: *mut Msghdr, flags: i32) -> isize;
    pub fn memfd_create(name: *const c_char, flags: u32) -> i32;
    pub fn pipe2(descriptors: *mut i32, flags: i32) -> i32;
    pub fn fcntl(fd: i32, command: i32, ...) -> i32;
    pub fn inotify_init1(flags: i32) -> i32;
    pub fn inotify_add_watch(fd: i32, path: *const c_char, mask: u32) -> i32;
    pub fn getpid() -> i32;
    pub fn getuid() -> u32;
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
}

/// Converts the conventional negative syscall result into `io::Error`.
pub fn cvt(result: i32) -> io::Result<i32> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// Rounds a control-message length up to `cmsghdr` alignment.
pub const fn cmsg_align(length: usize) -> usize {
    let align = std::mem::size_of::<usize>();
    (length + align - 1) & !(align - 1)
}
