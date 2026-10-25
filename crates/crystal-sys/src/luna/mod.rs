//! LunaOS backend stub.
//!
//! Every item mirrors the Linux backend's signature exactly (enforced by the
//! `parity` test in `lib.rs`) and fails loudly with the LunaOS facility that
//! must back it. `PORTING.md` maps each entry to the native ABI in
//! `os/kernel/luna-abi` and the POSIX layer in `os/userspace/libc`.
//!
//! Descriptor and socket *types* are re-exported from `std` on the assumption
//! that LunaOS ships a unix-family Rust `std` target layered on Luna libc
//! (`x86_64-unknown-luna`). If it does not, these become `Handle`-backed
//! newtypes with the same method surface.
//!
//! Never replace a `luna_gap!` with a success-returning placeholder; the
//! LunaOS libc policy forbids silent stubs and Crystal follows it.

/// Marks an unported operation and names the LunaOS facility it needs.
macro_rules! luna_gap {
    ($needs:literal) => {
        unimplemented!(concat!("crystal-sys LunaOS backend: requires ", $needs))
    };
}

pub mod fd {
    // Backed by `luna_abi::Handle` through libc descriptor translation
    // (DESCRIPTOR_CONTROL / DESCRIPTOR_INSTALL / HANDLE_CLOSE).
    pub use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
}

pub mod fs {
    // pread/pwrite map to IO_SUBMIT entries without `io_flags::CURRENT_OFFSET`.
    pub use std::os::unix::fs::FileExt;

    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        luna_gap!("object_kind::SOCKET reported through std::fs::FileType (BASIC_METADATA)")
    }
}

pub mod net {
    use crate::fd::{BorrowedFd, OwnedFd};
    use crate::net::Received;
    use std::io;

    // Requires address_family::UNIX stream/datagram sockets with filesystem
    // names, socketpair (socket_flags::PAIR), and listen/accept.
    pub use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};

    pub const MAX_RECV_FDS: usize = 8;

    pub fn send(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
        luna_gap!("SOCKET send on an address_family::UNIX stream")
    }

    pub fn send_with_fd(
        stream: &UnixStream,
        bytes: &[u8],
        fd: BorrowedFd<'_>,
    ) -> io::Result<usize> {
        luna_gap!("handle transfer attached to a UNIX socket message (SCM_RIGHTS equivalent)")
    }

    pub fn send_with_credentials(stream: &UnixStream, bytes: &[u8]) -> io::Result<usize> {
        luna_gap!("kernel-attested sender TaskCredentials on a UNIX socket message")
    }

    // The stub never pushes, but the signature must match the Linux backend.
    #[allow(clippy::ptr_arg)]
    pub fn recv_with_fds(
        stream: &UnixStream,
        buffer: &mut [u8],
        fds: &mut Vec<OwnedFd>,
    ) -> io::Result<Received> {
        luna_gap!("SOCKET receive returning transferred handles installed as descriptors")
    }
}

pub mod shm {
    use std::fs::File;
    use std::io;

    pub fn memfd(name: &str) -> io::Result<File> {
        luna_gap!("an anonymous resizable memory object that MEMORY_MAP can map shared")
    }
}

pub mod pipe {
    use std::fs::File;
    use std::io;

    pub fn nonblocking_read_pipe() -> io::Result<(File, File)> {
        luna_gap!("OBJECT_CREATE(create_kind::PIPE) plus a nonblocking FILE_STATUS flag")
    }
}

pub mod process {
    use crate::fd::{BorrowedFd, RawFd};
    use std::io;
    use std::process::{Child, Command};

    pub fn spawn_with_fd(
        command: &mut Command,
        fd: BorrowedFd<'_>,
        target: RawFd,
    ) -> io::Result<Child> {
        luna_gap!("TASK_CREATE(SPAWN_PROCESS, INHERIT_HANDLES) with a DUPLICATE_TO descriptor map")
    }

    pub fn user_id() -> u32 {
        luna_gap!("OBJECT_QUERY(Handle::SELF, TASK_CREDENTIALS).uid")
    }
}

pub mod pty {
    use std::ffi::CStr;
    use std::fs::File;
    use std::io;

    /// Requires a user-reachable PTY master/slave pair (the kernel line
    /// discipline exists in `luna-kernel/src/term/pty.rs`), session creation,
    /// controlling-terminal assignment, and hang-up delivery.
    pub struct Pty {
        master: File,
    }

    impl Pty {
        pub fn spawn(
            program: &CStr,
            argv: &[&CStr],
            environment: &[(&CStr, &CStr)],
        ) -> io::Result<Self> {
            luna_gap!("PTY pair creation, setsid, TASK_CREATE, and controlling-terminal assignment")
        }

        pub fn master(&self) -> &File {
            &self.master
        }

        pub fn resize(
            &self,
            columns: u16,
            rows: u16,
            pixel_width: u16,
            pixel_height: u16,
        ) -> io::Result<()> {
            luna_gap!("OBJECT_QUERY(SET, TERMINAL_WINDOW_SIZE) on the PTY master")
        }
    }
}

pub mod watch {
    use std::io;
    use std::path::Path;

    pub struct DirectoryWatcher {
        _private: (),
    }

    impl DirectoryWatcher {
        pub fn new(directory: &Path) -> io::Result<Self> {
            luna_gap!("a directory change-notification object registrable in WAIT_SET")
        }

        pub fn changed(&mut self) -> io::Result<bool> {
            luna_gap!("draining directory change notifications without blocking")
        }
    }
}

pub mod time {
    use crate::time::LocalTime;

    pub fn local_time() -> Option<LocalTime> {
        luna_gap!("CLOCK_SAMPLE(REALTIME) and libc localtime_r with timezone data")
    }
}
