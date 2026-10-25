//! Linux implementation of the Crystal OS boundary.

mod ffi;
pub mod net;
pub mod pty;

pub mod fd {
    pub use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
}

pub mod fs {
    pub use std::os::unix::fs::FileExt;

    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        std::os::unix::fs::FileTypeExt::is_socket(kind)
    }
}

pub mod shm {
    use super::ffi;
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::FromRawFd;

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

    impl DirectoryWatcher {
        pub fn new(directory: &Path) -> io::Result<Self> {
            let directory = CString::new(directory.as_os_str().as_encoded_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
            // SAFETY: inotify_init1 has no pointer arguments and returns a new fd.
            let fd = ffi::cvt(unsafe { ffi::inotify_init1(ffi::O_NONBLOCK | ffi::O_CLOEXEC) })?;
            // SAFETY: fd is uniquely owned after successful inotify_init1.
            let file = unsafe { File::from_raw_fd(fd) };
            let mask = ffi::IN_CLOSE_WRITE | ffi::IN_MOVED_TO | ffi::IN_CREATE;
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

pub mod time {
    use super::ffi;
    use crate::time::LocalTime;

    pub fn local_time() -> Option<LocalTime> {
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
    fn local_time_is_in_range() {
        let now = time::local_time().unwrap();
        assert!((1..=12).contains(&now.month) && (1..=31).contains(&now.day));
        assert!(now.hour < 24 && now.minute < 60 && now.year >= 2024);
    }
}
