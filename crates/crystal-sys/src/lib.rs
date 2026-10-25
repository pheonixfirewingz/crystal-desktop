//! Crystal's single operating-system boundary.
//!
//! Every other Crystal crate reaches the host OS only through this crate:
//! descriptor ownership, Unix-domain sockets with descriptor and credential
//! passing, anonymous shared memory, pipes, PTY-backed child processes,
//! directory change notification, credentials, and local wall-clock time.
//! Portable `std` facilities (`std::fs`, `std::thread`, `std::time::Instant`,
//! `std::process::Command`) remain usable directly.
//!
//! The Linux implementation lives in `src/linux/`. `src/luna/` is a stub that
//! mirrors the exact same signatures and documents what LunaOS must provide;
//! see `PORTING.md`. A unit test pins both backends to one signature list so
//! the stub cannot drift from the real implementation.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(any(target_os = "luna", all(test, target_os = "linux")))]
#[cfg_attr(
    not(target_os = "luna"),
    allow(dead_code, unused_imports, unused_variables)
)]
mod luna;
#[cfg(target_os = "luna")]
use luna as platform;

#[cfg(not(any(target_os = "linux", target_os = "luna")))]
compile_error!("crystal-sys supports only Linux and LunaOS targets");

/// Owned and borrowed OS descriptors.
pub mod fd {
    pub use crate::platform::fd::{
        AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd,
    };
}

/// Filesystem extensions beyond portable `std::fs`.
pub mod fs {
    /// Positioned `read_at`/`write_at` I/O on files.
    pub use crate::platform::fs::FileExt;

    /// Reports whether a directory entry is a socket node.
    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        crate::platform::fs::is_socket(kind)
    }
}

/// Unix-domain sockets and ancillary-data transfer.
pub mod net {
    use crate::fd::{BorrowedFd, OwnedFd};
    use std::io;

    pub use crate::platform::net::{UnixDatagram, UnixListener, UnixStream};

    /// Maximum descriptors one [`recv_with_fds`] call can accept.
    pub const MAX_RECV_FDS: usize = crate::platform::net::MAX_RECV_FDS;

    /// Result of one [`recv_with_fds`] call.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Received {
        /// Payload bytes written to the caller's buffer; zero means EOF.
        pub bytes: usize,
        /// The kernel discarded ancillary data that did not fit.
        pub control_truncated: bool,
    }

    /// Sends `bytes` in one message and returns the number of bytes accepted.
    pub fn send(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
        crate::platform::net::send(stream, bytes)
    }

    /// Sends `bytes` with one descriptor attached (`SCM_RIGHTS`).
    pub fn send_with_fd(
        stream: &UnixStream,
        bytes: &[u8],
        fd: BorrowedFd<'_>,
    ) -> io::Result<usize> {
        crate::platform::net::send_with_fd(stream, bytes, fd)
    }

    /// Sends `bytes` with the caller's pid/uid/gid attached (`SCM_CREDENTIALS`).
    pub fn send_with_credentials(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
        crate::platform::net::send_with_credentials(stream, bytes)
    }

    /// Receives one message into `buffer`, appending every attached
    /// descriptor to `fds` as an owned handle.
    pub fn recv_with_fds(
        stream: &UnixStream,
        buffer: &mut [u8],
        fds: &mut Vec<OwnedFd>,
    ) -> io::Result<Received> {
        crate::platform::net::recv_with_fds(stream, buffer, fds)
    }
}

/// Anonymous shared memory suitable for `wl_shm` pools.
pub mod shm {
    use std::fs::File;
    use std::io;

    /// Creates an anonymous, close-on-exec, resizable memory file.
    pub fn memfd(name: &str) -> io::Result<File> {
        crate::platform::shm::memfd(name)
    }
}

/// Pipes.
pub mod pipe {
    use std::fs::File;
    use std::io;

    /// Creates a close-on-exec pipe whose read end is nonblocking.
    /// Returns `(reader, writer)`.
    pub fn nonblocking_read_pipe() -> io::Result<(File, File)> {
        crate::platform::pipe::nonblocking_read_pipe()
    }
}

/// Process identity and descriptor inheritance.
pub mod process {
    use crate::fd::{BorrowedFd, RawFd};
    use std::io;
    use std::process::{Child, Command};

    /// Spawns `command` with `fd` duplicated into the child at `target`.
    pub fn spawn_with_fd(
        command: &mut Command,
        fd: BorrowedFd<'_>,
        target: RawFd,
    ) -> io::Result<Child> {
        crate::platform::process::spawn_with_fd(command, fd, target)
    }

    /// Real user ID of the calling process.
    pub fn user_id() -> u32 {
        crate::platform::process::user_id()
    }
}

/// Pseudoterminal-backed child sessions.
pub mod pty {
    pub use crate::platform::pty::Pty;
}

/// Directory change notification.
pub mod watch {
    pub use crate::platform::watch::DirectoryWatcher;
}

/// Wall-clock time in the local timezone.
pub mod time {
    /// Broken-down local time.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct LocalTime {
        pub year: i32,
        /// 1 through 12.
        pub month: u32,
        /// 1 through 31.
        pub day: u32,
        pub hour: u32,
        pub minute: u32,
        pub second: u32,
    }

    /// Current local time, or `None` when the host cannot convert it.
    pub fn local_time() -> Option<LocalTime> {
        crate::platform::time::local_time()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod parity {
    use std::ffi::CStr;
    use std::fs::{File, FileType};
    use std::io;
    use std::path::Path;
    use std::process::{Child, Command};

    /// Checks one written signature list against every named backend.
    macro_rules! assert_backend_signatures {
        ($($backend:ident),+) => {$({
            use crate::$backend as b;
            use b::fd::{BorrowedFd, OwnedFd, RawFd};
            use b::net::UnixStream;
            let _: fn(&FileType) -> bool = b::fs::is_socket;
            let _: usize = b::net::MAX_RECV_FDS;
            let _: fn(&UnixStream, &[u8]) -> io::Result<usize> = b::net::send;
            let _: fn(&UnixStream, &[u8], BorrowedFd<'_>) -> io::Result<usize> =
                b::net::send_with_fd;
            let _: fn(&UnixStream, &[u8]) -> io::Result<usize> = b::net::send_with_credentials;
            let _: fn(
                &UnixStream,
                &mut [u8],
                &mut Vec<OwnedFd>,
            ) -> io::Result<crate::net::Received> = b::net::recv_with_fds;
            let _: fn(&str) -> io::Result<File> = b::shm::memfd;
            let _: fn() -> io::Result<(File, File)> = b::pipe::nonblocking_read_pipe;
            let _: fn(&mut Command, BorrowedFd<'_>, RawFd) -> io::Result<Child> =
                b::process::spawn_with_fd;
            let _: fn() -> u32 = b::process::user_id;
            let _: fn(&CStr, &[&CStr], &[(&CStr, &CStr)]) -> io::Result<b::pty::Pty> =
                b::pty::Pty::spawn;
            let _: fn(&b::pty::Pty) -> &File = b::pty::Pty::master;
            let _: fn(&b::pty::Pty, u16, u16, u16, u16) -> io::Result<()> = b::pty::Pty::resize;
            let _: fn(&Path) -> io::Result<b::watch::DirectoryWatcher> =
                b::watch::DirectoryWatcher::new;
            let _: fn(&mut b::watch::DirectoryWatcher) -> io::Result<bool> =
                b::watch::DirectoryWatcher::changed;
            let _: fn() -> Option<crate::time::LocalTime> = b::time::local_time;
        })+};
    }

    #[test]
    fn luna_stub_mirrors_every_linux_signature() {
        assert_backend_signatures!(linux, luna);
    }
}
