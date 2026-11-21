//! Linux implementation of the Crystal OS boundary.

pub mod drm;
mod ffi;
pub mod gpu;
pub mod input;
mod libinput;
pub mod net;
pub mod pty;
mod vk;
pub mod vt;

pub mod fd {
    pub use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
}

pub mod fs {
    pub use std::os::unix::fs::FileExt;

    pub fn rename_noreplace(
        source: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<()> {
        use super::ffi;
        use std::ffi::CString;
        let path = |path: &std::path::Path| {
            CString::new(path.as_os_str().as_encoded_bytes())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
        };
        let source = path(source)?;
        let target = path(target)?;
        const AT_FDCWD: i32 = -100;
        const RENAME_NOREPLACE: u32 = 1;
        // SAFETY: both path pointers are valid NUL-terminated strings for the call.
        ffi::cvt(unsafe {
            ffi::renameat2(
                AT_FDCWD,
                source.as_ptr(),
                AT_FDCWD,
                target.as_ptr(),
                RENAME_NOREPLACE,
            )
        })?;
        Ok(())
    }

    pub fn path_from_bytes(bytes: Vec<u8>) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes).into()
    }

    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        std::os::unix::fs::FileTypeExt::is_socket(kind)
    }

    pub fn is_executable(metadata: &std::fs::Metadata) -> bool {
        std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0
    }

    pub fn set_executable(path: &std::path::Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        let mode = permissions.mode();
        permissions.set_mode(mode | (mode & 0o444) >> 2);
        std::fs::set_permissions(path, permissions)
    }
}

pub mod shm {
    use super::ffi;
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd};

    /// A `MAP_SHARED` read-write mapping, unmapped on drop.
    pub struct Mapping {
        address: *mut u8,
        length: usize,
    }

    // SAFETY: the mapping is plain shared memory owned by this value; access
    // goes through `&self`/`&mut self` borrows like any byte buffer.
    unsafe impl Send for Mapping {}
    // SAFETY: shared references only expose immutable byte views.
    unsafe impl Sync for Mapping {}

    impl Mapping {
        pub fn new(fd: BorrowedFd<'_>, length: usize, offset: u64) -> io::Result<Self> {
            if length == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty mapping"));
            }
            let offset = i64::try_from(offset)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mapping offset"))?;
            // SAFETY: a null hint with a live descriptor asks the kernel for a
            // fresh region; failure is reported as MAP_FAILED.
            let address = unsafe {
                ffi::mmap(
                    std::ptr::null_mut(),
                    length,
                    ffi::PROT_READ | ffi::PROT_WRITE,
                    ffi::MAP_SHARED,
                    fd.as_raw_fd(),
                    offset,
                )
            };
            if address == ffi::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { address, length })
        }

        pub fn bytes(&self) -> &[u8] {
            // SAFETY: the region is mapped readable for `length` bytes while
            // `self` lives.
            unsafe { std::slice::from_raw_parts(self.address, self.length) }
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            // SAFETY: as in `bytes`, and `&mut self` makes the view unique.
            unsafe { std::slice::from_raw_parts_mut(self.address, self.length) }
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: address/length describe a mapping created by `new`.
            unsafe { ffi::munmap(self.address, self.length) };
        }
    }

    pub fn memfd(name: &str) -> io::Result<File> {
        let name = CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "memfd name contains NUL"))?;
        // SAFETY: name is a valid NUL-terminated string.
        let fd = ffi::cvt(unsafe { ffi::memfd_create(name.as_ptr(), ffi::MFD_CLOEXEC) })?;
        // SAFETY: successful memfd_create returns ownership of a new descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub mod pipe {
    use super::ffi;
    use std::fs::File;
    use std::io;
    use std::os::fd::FromRawFd;

    pub fn nonblocking_read_pipe() -> io::Result<(File, File)> {
        let mut descriptors = [-1; 2];
        // SAFETY: `descriptors` points to storage for both returned descriptors.
        ffi::cvt(unsafe { ffi::pipe2(descriptors.as_mut_ptr(), ffi::O_CLOEXEC) })?;
        // SAFETY: pipe2 returned two new uniquely-owned descriptors.
        let (reader, writer) = unsafe {
            (
                File::from_raw_fd(descriptors[0]),
                File::from_raw_fd(descriptors[1]),
            )
        };
        set_nonblocking(descriptors[0])?;
        Ok((reader, writer))
    }

    pub(super) fn set_nonblocking(fd: i32) -> io::Result<()> {
        // SAFETY: F_GETFL/F_SETFL take only integer arguments on a live descriptor.
        let flags = ffi::cvt(unsafe { ffi::fcntl(fd, ffi::F_GETFL) })?;
        ffi::cvt(unsafe { ffi::fcntl(fd, ffi::F_SETFL, flags | ffi::O_NONBLOCK) })?;
        Ok(())
    }
}

pub mod process {
    use super::ffi;
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    pub fn spawn_with_fd(
        command: &mut Command,
        fd: BorrowedFd<'_>,
        target: RawFd,
    ) -> io::Result<Child> {
        let source = fd.as_raw_fd();
        // SAFETY: the closure only calls the async-signal-safe dup2 on a
        // descriptor that `fd` keeps open until `spawn` below returns.
        unsafe {
            command.pre_exec(move || {
                // SAFETY: source is live and target is private to the
                // not-yet-executed child process.
                if ffi::dup2(source, target) == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        command.spawn()
    }

    pub fn user_id() -> u32 {
        // SAFETY: getuid takes no arguments and cannot fail.
        unsafe { ffi::getuid() }
    }

    pub fn exit_notifier(child: &Child) -> io::Result<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor.
        let fd = unsafe { ffi::syscall(ffi::SYS_PIDFD_OPEN, child.id() as i64, 0i64) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a successful pidfd_open returns a uniquely owned descriptor.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
    }

    pub fn return_large_allocations() -> io::Result<()> {
        // glibc raises its mmap threshold after the first large free and then
        // keeps freed surface buffers in the heap. A fixed threshold makes
        // every block of 128 KiB or more an mmap that is unmapped on free.
        const M_MMAP_THRESHOLD: i32 = -3;
        // SAFETY: mallopt only adjusts allocator tunables; it is called
        // before the caller starts other threads.
        if unsafe { ffi::mallopt(M_MMAP_THRESHOLD, 128 * 1024) } == 1 {
            Ok(())
        } else {
            Err(io::Error::other("mallopt(M_MMAP_THRESHOLD) failed"))
        }
    }

    pub fn signal_process(pid: u32, signal: crate::process::ProcessSignal) -> io::Result<()> {
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to signal pid 0",
            ));
        }
        let pid = i32::try_from(pid)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid out of range"))?;
        let signo = match signal {
            crate::process::ProcessSignal::Terminate => 15,
            crate::process::ProcessSignal::Kill => 9,
            crate::process::ProcessSignal::Stop => 19,
            crate::process::ProcessSignal::Continue => 18,
        };
        // SAFETY: pid > 0 targets a single process with a standard POSIX signal number.
        ffi::cvt(unsafe { ffi::kill(pid, signo) }).map(|_| ())
    }
}

pub mod poll {
    use super::ffi;
    use crate::poll::{MAX_FDS, PollFd};
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};
    use std::time::Duration;

    pub fn wait(fds: &mut [PollFd<'_>], timeout: Option<Duration>) -> io::Result<usize> {
        if fds.len() > MAX_FDS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many poll fds",
            ));
        }
        let mut raw = [const {
            ffi::PollFd {
                fd: -1,
                events: 0,
                revents: 0,
            }
        }; MAX_FDS];
        for (slot, entry) in raw.iter_mut().zip(fds.iter()) {
            slot.fd = entry.fd.as_raw_fd();
            slot.events = ffi::POLLIN;
        }
        // Round up so a sub-millisecond deadline sleeps instead of spinning.
        let milliseconds = timeout.map_or(-1, |timeout| {
            i32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        });
        // SAFETY: raw holds fds.len() initialized pollfd entries.
        let ready = unsafe { ffi::poll(raw.as_mut_ptr(), fds.len() as u64, milliseconds) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            for entry in fds.iter_mut() {
                entry.ready = false;
            }
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(0)
            } else {
                Err(error)
            };
        }
        for (slot, entry) in raw.iter().zip(fds.iter_mut()) {
            entry.ready = slot.revents & (ffi::POLLIN | ffi::POLLERR | ffi::POLLHUP) != 0;
        }
        Ok(ready as usize)
    }

    /// Nonblocking eventfd counter.
    pub struct Waker {
        file: File,
    }

    impl Waker {
        pub fn new() -> io::Result<Self> {
            // SAFETY: eventfd has no pointer arguments and returns a new fd.
            let fd = ffi::cvt(unsafe { ffi::eventfd(0, ffi::EFD_NONBLOCK | ffi::EFD_CLOEXEC) })?;
            // SAFETY: fd is uniquely owned after a successful eventfd call.
            Ok(Self {
                file: unsafe { File::from_raw_fd(fd) },
            })
        }

        pub fn wake(&self) {
            // A full counter (EAGAIN) is already readable, so the wake is not lost.
            let _ = (&self.file).write(&1u64.to_ne_bytes());
        }

        pub fn drain(&self) -> bool {
            let mut value = [0u8; 8];
            matches!((&self.file).read(&mut value), Ok(8))
        }
    }

    impl AsFd for Waker {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.file.as_fd()
        }
    }
}

pub mod signal {
    use super::ffi;
    use crate::signal::Signal;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::fd::{AsFd, BorrowedFd, FromRawFd};

    fn number(signal: Signal) -> i32 {
        match signal {
            Signal::Hangup => 1,
            Signal::Interrupt => 2,
            Signal::User1 => 10,
            Signal::User2 => 12,
            Signal::Terminate => 15,
        }
    }

    pub struct SignalStream {
        file: File,
    }

    impl SignalStream {
        pub fn new(signals: &[Signal]) -> io::Result<Self> {
            let mut set = ffi::SigSet { bits: [0; 16] };
            // SAFETY: set is a valid sigset_t for every call below.
            unsafe {
                ffi::sigemptyset(&mut set);
                for signal in signals {
                    ffi::sigaddset(&mut set, number(*signal));
                }
            }
            // SAFETY: set is initialized; a null old-mask pointer is allowed.
            let result =
                unsafe { ffi::pthread_sigmask(ffi::SIG_BLOCK, &set, std::ptr::null_mut()) };
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            // SAFETY: -1 requests a new signalfd for the initialized mask.
            let fd =
                ffi::cvt(unsafe { ffi::signalfd(-1, &set, ffi::SFD_NONBLOCK | ffi::SFD_CLOEXEC) })?;
            // SAFETY: fd is uniquely owned after a successful signalfd call.
            Ok(Self {
                file: unsafe { File::from_raw_fd(fd) },
            })
        }

        pub fn read(&mut self) -> io::Result<Option<Signal>> {
            // `signalfd_siginfo` is 128 bytes; `ssi_signo` is the first field.
            let mut info = [0u8; 128];
            loop {
                match self.file.read(&mut info) {
                    Ok(128) => {
                        let signo = i32::from_ne_bytes(info[..4].try_into().unwrap());
                        let signal = [
                            Signal::Hangup,
                            Signal::Interrupt,
                            Signal::User1,
                            Signal::User2,
                            Signal::Terminate,
                        ]
                        .into_iter()
                        .find(|signal| number(*signal) == signo);
                        if signal.is_some() {
                            return Ok(signal);
                        }
                    }
                    Ok(_) => return Ok(None),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
        }
    }

    impl AsFd for SignalStream {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.file.as_fd()
        }
    }
}

pub mod watch {
    use super::ffi;
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::fd::FromRawFd;
    use std::path::Path;

    /// Nonblocking inotify watch for files created, closed after writing, or
    /// renamed into one directory.
    pub struct DirectoryWatcher {
        file: File,
    }

    impl std::os::fd::AsFd for DirectoryWatcher {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.file.as_fd()
        }
    }

    impl DirectoryWatcher {
        pub fn new(directory: &Path) -> io::Result<Self> {
            let directory = CString::new(directory.as_os_str().as_encoded_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
            // SAFETY: inotify_init1 has no pointer arguments and returns a new fd.
            let fd = ffi::cvt(unsafe { ffi::inotify_init1(ffi::O_NONBLOCK | ffi::O_CLOEXEC) })?;
            // SAFETY: fd is uniquely owned after successful inotify_init1.
            let file = unsafe { File::from_raw_fd(fd) };
            let mask = ffi::IN_CLOSE_WRITE
                | ffi::IN_MOVED_TO
                | ffi::IN_CREATE
                | ffi::IN_DELETE
                | ffi::IN_DELETE_SELF
                | ffi::IN_MOVE_SELF
                | ffi::IN_MOVED_FROM
                | ffi::IN_ATTRIB;
            // SAFETY: fd is live and directory is a valid NUL-terminated pathname.
            ffi::cvt(unsafe { ffi::inotify_add_watch(fd, directory.as_ptr(), mask) })?;
            Ok(Self { file })
        }

        /// Drains pending events and reports whether any arrived.
        pub fn changed(&mut self) -> io::Result<bool> {
            let mut buffer = [0u8; 4096];
            match self.file.read(&mut buffer) {
                Ok(0) => Ok(false),
                Ok(_) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
                Err(error) => Err(error),
            }
        }
    }
}

pub mod uevent {
    use super::ffi;
    use crate::uevent::Uevent;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::fd::FromRawFd;

    const ENOBUFS: i32 = 105;

    /// Nonblocking `NETLINK_KOBJECT_UEVENT` socket subscribed to the kernel's
    /// uevent broadcast group.
    pub struct UeventSocket {
        file: File,
    }

    impl std::os::fd::AsFd for UeventSocket {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.file.as_fd()
        }
    }

    impl UeventSocket {
        pub fn open() -> io::Result<Self> {
            // SAFETY: socket has no pointer arguments and returns a new fd.
            let fd = ffi::cvt(unsafe {
                ffi::socket(
                    ffi::AF_NETLINK,
                    ffi::SOCK_DGRAM | ffi::SOCK_NONBLOCK | ffi::SOCK_CLOEXEC,
                    ffi::NETLINK_KOBJECT_UEVENT,
                )
            })?;
            // SAFETY: fd is uniquely owned after a successful socket call.
            let file = unsafe { File::from_raw_fd(fd) };
            let address = ffi::SockaddrNl {
                family: ffi::AF_NETLINK as u16,
                pad: 0,
                pid: 0,
                groups: 1,
            };
            // SAFETY: address is a live sockaddr_nl of the length passed.
            ffi::cvt(unsafe {
                ffi::bind(fd, &address, std::mem::size_of::<ffi::SockaddrNl>() as u32)
            })?;
            Ok(Self { file })
        }

        /// Reads one pending uevent; `None` once the socket is drained.
        /// Malformed datagrams are skipped.
        pub fn read(&mut self) -> io::Result<Option<Uevent>> {
            let mut buffer = [0u8; 8192];
            loop {
                match self.file.read(&mut buffer) {
                    Ok(0) => return Ok(None),
                    Ok(length) => {
                        if let Some(event) = crate::uevent::parse(&buffer[..length]) {
                            return Ok(Some(event));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    // The receive queue overflowed while nobody read it; the
                    // lost events are skipped and reading continues.
                    Err(error) if error.raw_os_error() == Some(ENOBUFS) => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

pub mod time {
    use super::ffi;
    use crate::time::LocalTime;

    pub const MONOTONIC_CLOCK_ID: u32 = ffi::CLOCK_MONOTONIC as u32;

    pub fn monotonic() -> std::time::Duration {
        let mut now = ffi::Timespec {
            seconds: 0,
            nanoseconds: 0,
        };
        // SAFETY: clock_gettime writes one timespec to a valid pointer.
        // CLOCK_MONOTONIC always exists on Linux, so it cannot fail.
        unsafe { ffi::clock_gettime(ffi::CLOCK_MONOTONIC, &mut now) };
        std::time::Duration::new(
            u64::try_from(now.seconds).unwrap_or(0),
            u32::try_from(now.nanoseconds).unwrap_or(0),
        )
    }

    pub fn local_time() -> Option<LocalTime> {
        // `localtime_r` reads the zone only once; `tzset` re-reads it when
        // /etc/localtime changed, so a new time zone applies at once.
        // SAFETY: tzset takes no arguments and updates libc's zone state.
        unsafe { ffi::tzset() };
        // SAFETY: time accepts a null output pointer.
        let timestamp = unsafe { ffi::time(std::ptr::null_mut()) };
        let mut local = std::mem::MaybeUninit::<ffi::Tm>::uninit();
        // SAFETY: localtime_r initializes `local` from a valid time_t value.
        if unsafe { ffi::localtime_r(&timestamp, local.as_mut_ptr()) }.is_null() {
            return None;
        }
        // SAFETY: successful localtime_r initialized the full `Tm` value.
        let local = unsafe { local.assume_init() };
        Some(LocalTime {
            year: local.year.saturating_add(1900),
            month: u32::try_from(local.month).ok()? + 1,
            day: u32::try_from(local.day).ok()?,
            hour: u32::try_from(local.hour).ok()?,
            minute: u32::try_from(local.minute).ok()?,
            second: u32::try_from(local.second).ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn cvt_preserves_success() {
        assert_eq!(ffi::cvt(7).unwrap(), 7);
        assert!(ffi::cvt(-1).is_err());
    }

    #[test]
    fn memfd_is_resizable_and_positioned() {
        use fs::FileExt;
        let file = shm::memfd("crystal-sys-test").unwrap();
        file.set_len(16).unwrap();
        file.write_all_at(b"abcd", 8).unwrap();
        let mut bytes = [0u8; 4];
        file.read_exact_at(&mut bytes, 8).unwrap();
        assert_eq!(&bytes, b"abcd");
        assert!(shm::memfd("nul\0name").is_err());
    }

    #[test]
    fn pipe_reader_is_nonblocking() {
        let (mut reader, mut writer) = pipe::nonblocking_read_pipe().unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(
            reader.read(&mut byte).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        writer.write_all(b"x").unwrap();
        assert_eq!(reader.read(&mut byte).unwrap(), 1);
    }

    #[test]
    fn directory_watcher_sees_created_files() {
        let directory =
            std::env::temp_dir().join(format!("crystal-sys-watch-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let mut watcher = watch::DirectoryWatcher::new(&directory).unwrap();
        assert!(!watcher.changed().unwrap());
        std::fs::write(directory.join("config.json"), b"{}").unwrap();
        assert!(watcher.changed().unwrap());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn uevent_socket_opens_and_reads_nonblocking() {
        let mut socket = uevent::UeventSocket::open().unwrap();
        // Nothing is pending in a quiet test run; the read must not block.
        while socket.read().unwrap().is_some() {}
    }

    #[test]
    fn waker_wakes_poll_once_until_drained() {
        use crate::poll::PollFd;
        use std::os::fd::AsFd;
        let waker = poll::Waker::new().unwrap();
        let mut fds = [PollFd::readable(waker.as_fd())];
        let timeout = Some(std::time::Duration::ZERO);
        assert_eq!(poll::wait(&mut fds, timeout).unwrap(), 0);
        waker.wake();
        waker.wake();
        assert_eq!(poll::wait(&mut fds, timeout).unwrap(), 1);
        assert!(fds[0].is_ready());
        assert!(waker.drain());
        assert!(!waker.drain());
        assert_eq!(poll::wait(&mut fds, timeout).unwrap(), 0);
    }

    #[test]
    fn shared_mapping_sees_file_writes() {
        use fs::FileExt;
        use std::os::fd::AsFd;
        let file = shm::memfd("crystal-sys-map").unwrap();
        file.set_len(4096).unwrap();
        let mut mapping = shm::Mapping::new(file.as_fd(), 4096, 0).unwrap();
        file.write_all_at(b"xy", 10).unwrap();
        assert_eq!(&mapping.bytes()[10..12], b"xy");
        mapping.bytes_mut()[0] = 7;
        let mut byte = [0u8];
        file.read_exact_at(&mut byte, 0).unwrap();
        assert_eq!(byte[0], 7);
    }

    #[test]
    fn exit_notifier_becomes_readable() {
        use crate::poll::PollFd;
        use std::os::fd::AsFd;
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let notifier = process::exit_notifier(&child).unwrap();
        let mut fds = [PollFd::readable(notifier.as_fd())];
        assert_eq!(
            poll::wait(&mut fds, Some(std::time::Duration::from_secs(5))).unwrap(),
            1
        );
        child.wait().unwrap();
    }

    #[test]
    fn monotonic_never_goes_back() {
        let first = time::monotonic();
        let second = time::monotonic();
        assert!(second >= first && first > std::time::Duration::ZERO);
        assert_eq!(time::MONOTONIC_CLOCK_ID, 1);
    }

    #[test]
    fn local_time_is_in_range() {
        let now = time::local_time().unwrap();
        assert!((1..=12).contains(&now.month) && (1..=31).contains(&now.day));
        assert!(now.hour < 24 && now.minute < 60 && now.year >= 2024);
    }
}

#[cfg(test)]
mod directory_watcher_tests {
    use crate::{fd::AsFd, poll, watch::DirectoryWatcher};

    #[test]
    fn watches_removal_and_moves_out() {
        let base =
            std::env::temp_dir().join(format!("crystal-watch-removal-{}", std::process::id()));
        let watched = base.join("watched");
        std::fs::create_dir_all(&watched).unwrap();
        let removed = watched.join("removed");
        let moved = watched.join("moved");
        std::fs::write(&removed, b"remove").unwrap();
        std::fs::write(&moved, b"move").unwrap();
        let mut watcher = DirectoryWatcher::new(&watched).unwrap();
        let assert_changed = |watcher: &mut DirectoryWatcher| {
            let mut fds = [poll::PollFd::readable(watcher.as_fd())];
            assert_eq!(
                poll::wait(&mut fds, Some(std::time::Duration::ZERO)).unwrap(),
                1
            );
            assert!(watcher.changed().unwrap());
        };
        std::fs::remove_file(&removed).unwrap();
        assert_changed(&mut watcher);
        std::fs::rename(&moved, base.join("moved")).unwrap();
        assert_changed(&mut watcher);
        std::fs::remove_dir_all(base).unwrap();
    }
}

pub mod power;
pub mod rfkill;
pub mod route;
pub mod system;
