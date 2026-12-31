//! Crystal's single operating-system boundary.
//!
//! Every other Crystal crate reaches the host OS only through this crate:
//! descriptor ownership, Unix-domain sockets with descriptor and credential
//! passing, anonymous shared memory and shared mappings, pipes, PTY-backed
//! child processes, readiness waiting, wakeups, signals, directory change
//! notification, credentials, local wall-clock time, and the direct-hardware
//! session (DRM/KMS scan-out, evdev input, and virtual-terminal control),
//! and the keyring's encrypted transfer session (on the only registry
//! crates outside Opal, which no other crate may name).
//! Portable `std` facilities (`std::fs`, `std::thread`, `std::time::Instant`,
//! `std::process::Command`) remain usable directly.
//!
//! The Linux implementation lives in `src/linux/`. `src/luna/` is a stub that
//! mirrors the exact same signatures and documents what LunaOS must provide;
//! see `PORTING.md`. A unit test pins both backends to one signature list so
//! the stub cannot drift from the real implementation.

// The only crate allowed `unsafe`: the workspace denies it everywhere else.
#![allow(unsafe_code)]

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

pub mod simd;

/// Owned and borrowed OS descriptors.
pub mod fd {
    pub use crate::platform::fd::{
        AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd,
    };
}

/// Filesystem extensions beyond portable `std::fs`.
pub mod fs {
    /// Renames a path only if the destination does not exist. On filesystems
    /// that cannot do that atomically (many FUSE ones), a regular file is
    /// hard-linked to the new name and unlinked from the old one, and
    /// anything else is renamed after checking that the destination is free.
    pub fn rename_noreplace(
        source: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<()> {
        crate::platform::fs::rename_noreplace(source, target)
    }

    /// A file mapped read-only, for large files that are only read (fonts).
    /// Its pages are shared through the page cache with every process that
    /// maps the same file, and only the parts read are resident. Map only
    /// files that are replaced rather than rewritten in place (system
    /// fonts): truncating a mapped file would fault its readers.
    pub use crate::platform::fs::MappedFile;

    /// Builds a Unix path from bytes read from a filesystem interchange format.
    pub fn path_from_bytes(bytes: Vec<u8>) -> std::path::PathBuf {
        crate::platform::fs::path_from_bytes(bytes)
    }

    /// Positioned `read_at`/`write_at` I/O on files.
    pub use crate::platform::fs::FileExt;
    pub use std::fs::{
        File, Metadata, OpenOptions, canonicalize, create_dir, create_dir_all, metadata, read,
        read_dir, read_link, read_to_string, remove_dir_all, remove_file, rename, symlink_metadata,
        write,
    };

    /// Creates a symbolic link at `link` whose target is `target` (stored as
    /// given, not resolved). Fails if `link` exists.
    pub fn symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        crate::platform::fs::symlink(target, link)
    }

    /// Reports whether a directory entry is a socket node.
    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        crate::platform::fs::is_socket(kind)
    }

    /// Reports whether a directory entry is a block device node.
    pub fn is_block_device(kind: &std::fs::FileType) -> bool {
        crate::platform::fs::is_block_device(kind)
    }

    /// Reports whether any execute permission bit is set.
    pub fn is_executable(metadata: &std::fs::Metadata) -> bool {
        crate::platform::fs::is_executable(metadata)
    }

    /// The filesystem a file is on (`st_dev`): two files share a disk, and
    /// a rename between them can work, only when theirs are equal.
    pub fn device_id(metadata: &std::fs::Metadata) -> u64 {
        crate::platform::fs::device_id(metadata)
    }

    /// The user that owns the file.
    pub fn owner_id(metadata: &std::fs::Metadata) -> u32 {
        crate::platform::fs::owner_id(metadata)
    }

    /// Permission bits with setuid, setgid and sticky (`0o7777`).
    pub fn mode_bits(metadata: &std::fs::Metadata) -> u32 {
        crate::platform::fs::mode_bits(metadata)
    }

    /// Reports whether root owns the file and neither its group nor others
    /// may write it: nobody but root can have replaced it.
    pub fn is_root_owned_and_protected(metadata: &std::fs::Metadata) -> bool {
        crate::platform::fs::is_root_owned_and_protected(metadata)
    }

    /// Grants execute permission to everyone who may read the file.
    pub fn set_executable(path: &std::path::Path) -> std::io::Result<()> {
        crate::platform::fs::set_executable(path)
    }

    /// Sets a file's permission bits (`0o666` and the like).
    pub fn set_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        crate::platform::fs::set_mode(path, mode)
    }

    /// Creates a directory only its owner may enter (mode `0o700`).
    pub fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
        crate::platform::fs::create_private_dir(path)
    }

    /// Creates a file for writing that only its owner may open (mode
    /// `0o600`). Fails if `path` exists.
    pub fn create_private_file(path: &std::path::Path) -> std::io::Result<File> {
        crate::platform::fs::create_private_file(path)
    }

    /// Opens `path` for reading only if it is a regular file. The open does
    /// not block, so a FIFO or device with a matching name cannot hang the
    /// caller; anything but a regular file is refused (`InvalidInput`).
    pub fn open_regular(path: &std::path::Path) -> std::io::Result<File> {
        crate::platform::fs::open_regular(path)
    }

    /// Writes everything pending on the filesystem that holds `file` to its
    /// disk, and reports errors. For a tree of new files this is one disk
    /// flush where [`File::sync_all`] needs one per file.
    pub fn sync_filesystem(file: &File) -> std::io::Result<()> {
        crate::platform::fs::sync_filesystem(file)
    }

    /// Changes a file's owner and group (root only, in practice).
    pub fn chown(path: &std::path::Path, uid: u32, gid: u32) -> std::io::Result<()> {
        crate::platform::fs::chown(path, uid, gid)
    }

    /// Reads a file of at most `max` bytes as `user` (uid, gid, and
    /// supplementary groups): a root process reading a path a user controls
    /// gets no more than that user could read (no symbolic links to root's
    /// files). A child process does the read under a deadline, so a FIFO or
    /// a stalled NFS or FUSE server cannot block the caller for long.
    ///
    /// A child that does not exit even when killed (a FUSE read the server
    /// never answers) is left in `stuck`; poll its `fds` and `reap` it.
    /// While too many are stuck, new reads are refused (`ResourceBusy`).
    pub fn read_as_user(
        path: &std::path::Path,
        user: &crate::session::User,
        max: u64,
        stuck: &mut StuckReads,
    ) -> std::io::Result<Vec<u8>> {
        crate::platform::fs::read_as_user(path, user, max, stuck)
    }

    /// Reads that `read_as_user` had to leave running; see there.
    pub use crate::platform::fs::StuckReads;

    /// Checks that `path` is a root-owned install: an absolute path whose
    /// last component is not a symbolic link, that resolves to a regular
    /// file owned by root (uid 0) and not writable by group or others, and
    /// every directory above it (on the path as given and on the resolved
    /// path) owned by root and not writable by group or others. Then no
    /// process of an unprivileged user can replace the file or put another
    /// next to it. Returns the resolved path. `NotFound` when the file does
    /// not exist, `PermissionDenied` naming the first component that fails.
    pub fn root_owned_file(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        crate::platform::fs::root_owned_file(path)
    }

    /// Filesystem capacity reported by [`statvfs`].
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct FsSpace {
        /// Total filesystem capacity in bytes.
        pub total_bytes: u64,
        /// Free bytes available to unprivileged users.
        pub available_bytes: u64,
        /// Total free bytes (including blocks reserved for root).
        pub free_bytes: u64,
    }

    impl FsSpace {
        /// Bytes currently in use (`total - free`, saturated).
        pub fn used_bytes(self) -> u64 {
            self.total_bytes.saturating_sub(self.free_bytes)
        }
    }

    /// Opens `path` for reading only if it is a regular file of at most
    /// `max` bytes, checked on the open file. The last component may not
    /// be a symbolic link, and a FIFO or device fails at once instead of
    /// blocking. For paths another process names (a notification image).
    pub fn open_untrusted_file(path: &std::path::Path, max: u64) -> std::io::Result<File> {
        crate::platform::fs::open_untrusted_file(path, max)
    }

    /// Resolves an open file descriptor to its canonical filesystem path.
    pub fn fd_path(fd: crate::fd::BorrowedFd<'_>) -> std::io::Result<std::path::PathBuf> {
        crate::platform::fs::fd_path(fd)
    }

    /// Queries capacity statistics for the filesystem containing `path`.
    pub fn statvfs(path: &std::path::Path) -> std::io::Result<FsSpace> {
        crate::platform::fs::statvfs(path)
    }

    /// Replaces `path` with `bytes` so that readers, and the disk after a
    /// crash, see the old file or the new one and never a mix: the bytes
    /// go to a new hidden file beside it, which is flushed to disk, renamed
    /// over `path`, and then the directory is flushed too. Missing parent
    /// directories are created. On error the temporary file is removed.
    ///
    /// The new file gets `mode` when given, else the old file's
    /// permissions, else the defaults for new files. An existing `path`
    /// must be a regular file: a symbolic link, directory or device there
    /// is an error (`InvalidInput`), so a link is never followed or
    /// replaced.
    pub fn write_atomic(
        path: &std::path::Path,
        bytes: &[u8],
        mode: Option<u32>,
    ) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind, Write};
        use std::sync::atomic::{AtomicU32, Ordering};
        static TEMP_ID: AtomicU32 = AtomicU32::new(0);

        let name = path
            .file_name()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "the path names no file"))?;
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => std::path::Path::new("."),
        };
        create_dir_all(parent)?;
        let existing = match symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => Some(metadata),
            Ok(_) => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "the destination is not a regular file",
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        // A short stem of the name keeps the temporary name within limits.
        let stem: String = name.to_string_lossy().chars().take(32).collect();
        let (temp, mut file) = loop {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temp = parent.join(format!(".{stem}.{}.{id}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => break (temp, file),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let result = (|| {
            match (mode, existing) {
                (Some(mode), _) => set_mode(&temp, mode)?,
                (None, Some(metadata)) => file.set_permissions(metadata.permissions())?,
                (None, None) => {}
            }
            file.write_all(bytes)?;
            file.sync_all()?;
            rename(&temp, path)?;
            File::open(parent)?.sync_all()
        })();
        if result.is_err() {
            let _ = remove_file(&temp);
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn writes_atomically_and_keeps_permissions() {
            let dir =
                std::env::temp_dir().join(format!("crystal-sys-atomic-{}", std::process::id()));
            let path = dir.join("nested/note.md");
            write_atomic(&path, b"one", None).unwrap();
            assert_eq!(read(&path).unwrap(), b"one");
            set_mode(&path, 0o600).unwrap();
            write_atomic(&path, b"two", None).unwrap();
            assert_eq!(read(&path).unwrap(), b"two");
            assert!(!is_executable(&metadata(&path).unwrap()));
            write_atomic(&path, b"three", Some(0o755)).unwrap();
            assert!(is_executable(&metadata(&path).unwrap()));
            let link = dir.join("link");
            symlink(&path, &link).unwrap();
            let error = write_atomic(&link, b"x", None).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(read(&path).unwrap(), b"three");
            let left: Vec<_> = read_dir(dir.join("nested")).unwrap().collect();
            assert_eq!(left.len(), 1, "no temporary file is left behind");
            remove_dir_all(dir).unwrap();
        }
    }
}

/// The XDG base directories and the home folder, from the environment.
///
/// One rule for every variable: unset, empty, or not an absolute path all
/// count as unset, as the XDG Base Directory specification says ("all
/// paths set in these environment variables must be absolute; if an
/// implementation encounters a relative path it should consider the path
/// invalid and ignore it"). The `*_home` directories then fall back to
/// their place under [`home`]; with no usable `HOME` they are `None`.
pub mod dirs {
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn absolute(value: Option<OsString>) -> Option<PathBuf> {
        value.map(PathBuf::from).filter(|path| path.is_absolute())
    }

    /// The path in the environment variable `name`, by this module's
    /// rule: `None` when it is unset, empty or relative.
    pub fn variable(name: &str) -> Option<PathBuf> {
        absolute(std::env::var_os(name))
    }

    fn home_or(name: &str, below_home: &str) -> Option<PathBuf> {
        variable(name).or_else(|| Some(home()?.join(below_home)))
    }

    fn list(value: Option<OsString>, default: &str) -> Vec<PathBuf> {
        let value = value.filter(|value| !value.is_empty());
        let value = value.as_deref().unwrap_or(default.as_ref());
        std::env::split_paths(value)
            .filter(|path| path.is_absolute())
            .collect()
    }

    /// `$HOME`.
    pub fn home() -> Option<PathBuf> {
        variable("HOME")
    }

    /// `$XDG_CONFIG_HOME`, else `~/.config`.
    pub fn config_home() -> Option<PathBuf> {
        home_or("XDG_CONFIG_HOME", ".config")
    }

    /// `$XDG_DATA_HOME`, else `~/.local/share`.
    pub fn data_home() -> Option<PathBuf> {
        home_or("XDG_DATA_HOME", ".local/share")
    }

    /// `$XDG_STATE_HOME`, else `~/.local/state`.
    pub fn state_home() -> Option<PathBuf> {
        home_or("XDG_STATE_HOME", ".local/state")
    }

    /// `$XDG_CACHE_HOME`, else `~/.cache`.
    pub fn cache_home() -> Option<PathBuf> {
        home_or("XDG_CACHE_HOME", ".cache")
    }

    /// `$XDG_RUNTIME_DIR`. It has no fallback.
    pub fn runtime_dir() -> Option<PathBuf> {
        variable("XDG_RUNTIME_DIR")
    }

    /// `$XDG_DATA_DIRS` (else `/usr/local/share:/usr/share`), most
    /// important first, relative entries dropped. [`data_home`] is not in
    /// it.
    pub fn data_dirs() -> Vec<PathBuf> {
        list(
            std::env::var_os("XDG_DATA_DIRS"),
            "/usr/local/share:/usr/share",
        )
    }

    /// `$XDG_CONFIG_DIRS` (else `/etc/xdg`), most important first,
    /// relative entries dropped. [`config_home`] is not in it.
    pub fn config_dirs() -> Vec<PathBuf> {
        list(std::env::var_os("XDG_CONFIG_DIRS"), "/etc/xdg")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn empty_or_relative_values_count_as_unset() {
            assert_eq!(absolute(None), None);
            assert_eq!(absolute(Some("".into())), None);
            assert_eq!(absolute(Some("relative/dir".into())), None);
            assert_eq!(absolute(Some("/x".into())), Some(PathBuf::from("/x")));
            assert_eq!(
                list(None, "/usr/local/share:/usr/share"),
                [
                    PathBuf::from("/usr/local/share"),
                    PathBuf::from("/usr/share")
                ]
            );
            assert_eq!(
                list(Some("".into()), "/etc/xdg"),
                [PathBuf::from("/etc/xdg")]
            );
            assert_eq!(
                list(Some("rel::/opt/share".into()), "/etc/xdg"),
                [PathBuf::from("/opt/share")]
            );
        }
    }
}

/// Names handed to package managers.
pub mod packages {
    /// Whether `name` is safe to pass to a package manager (pacman,
    /// apt-get, dnf) or Flatpak as one argument: 1 to 256 ASCII letters,
    /// digits and `. _ + - : @`, not starting with `-` or `.` (so it cannot
    /// be read as an option or a hidden path) and without `..`. The root
    /// helper checks every name with this before running anything.
    pub fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 256
            && !name.starts_with(['-', '.'])
            && !name.contains("..")
            && name.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-' | b':' | b'@')
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn accepts_only_plain_package_names() {
            assert!(valid_name("firefox"));
            assert!(valid_name("org.mozilla.firefox"));
            assert!(valid_name("libc6:amd64"));
            assert!(valid_name("g++"));
            assert!(!valid_name(""));
            assert!(!valid_name("-rf"));
            assert!(!valid_name("--root=/"));
            assert!(!valid_name(".hidden"));
            assert!(!valid_name("a..b"));
            assert!(!valid_name("foo/bar"));
            assert!(!valid_name("foo bar"));
            assert!(!valid_name(&"a".repeat(257)));
        }
    }
}

/// Unix-domain sockets and ancillary-data transfer.
pub mod net {
    use crate::fd::{BorrowedFd, OwnedFd};
    use std::io;

    pub use crate::platform::net::{UnixDatagram, UnixListener, UnixStream};

    /// Takes the Unix stream socket a parent left open as descriptor `fd`
    /// (Crystal passes authenticated compositor connections this way) and
    /// returns it duplicated with close-on-exec, so programs this process
    /// starts never inherit it; the inherited descriptor is closed. Call it
    /// before opening anything else. Each descriptor is taken at most once,
    /// and standard input, output, and error, or anything but a socket, are
    /// refused.
    pub fn take_inherited_stream(fd: crate::fd::RawFd) -> io::Result<UnixStream> {
        use std::sync::Mutex;
        static TAKEN: Mutex<Vec<crate::fd::RawFd>> = Mutex::new(Vec::new());
        let mut taken = TAKEN
            .lock()
            .expect("inherited-descriptor list lock poisoned");
        if fd < 3 || taken.contains(&fd) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an inherited descriptor",
            ));
        }
        let stream = crate::platform::net::take_inherited_stream(fd)?;
        taken.push(fd);
        Ok(stream)
    }

    /// Converts an owned Unix socket descriptor into a non-blocking
    /// [`UnixListener`] (used by `wp_security_context_v1` in `crystal-comp`).
    pub fn listener_from_fd(fd: crate::fd::OwnedFd) -> io::Result<UnixListener> {
        crate::platform::net::listener_from_fd(fd)
    }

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

    /// The peer process ID of a connected Unix stream socket (`SO_PEERCRED` on
    /// Linux), or `None` when unavailable.
    pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
        crate::platform::net::peer_pid(stream)
    }

    /// The user ID of the process that connected `stream`, as the kernel
    /// recorded it at connect time, or `None` when unavailable.
    pub fn peer_uid(stream: &UnixStream) -> Option<u32> {
        crate::platform::net::peer_uid(stream)
    }

    /// The resolved executable of the process that connected `stream`, as
    /// [`crate::process::launch_origin`] reports it. Where the kernel can
    /// name the peer by a process descriptor taken from the socket
    /// (`SO_PEERPIDFD`, Linux 6.5), the answer is checked against that
    /// descriptor after the path is read, so a peer that exited and whose
    /// pid was reused never lends another process's executable. Older
    /// kernels give only the `SO_PEERCRED` pid, which can name a reused
    /// process, so there the answer is always `None` (no peer counts as a
    /// Crystal app). A peer that `exec`s after connecting reports its new
    /// executable.
    pub fn peer_executable(stream: &UnixStream) -> Option<String> {
        crate::platform::net::peer_executable(stream)
    }

    /// Names of the variables a compositor-spawned accessibility consumer
    /// finds its connection in.
    pub const A11Y_FD_VAR: &str = "CRYSTAL_A11Y_FD";
    pub const A11Y_KIND_VAR: &str = "CRYSTAL_A11Y_KIND";

    /// For an accessibility consumer the compositor spawned
    /// (`plan/accessibility.md`): reads `CRYSTAL_A11Y_FD` and
    /// `CRYSTAL_A11Y_KIND`, marks both as removed for every child started
    /// through [`crate::process::spawn`] (and [`crate::process::
    /// apply_child_environment`]), so programs it starts never learn them,
    /// then takes descriptor 3 with [`take_inherited_stream`] (a
    /// close-on-exec duplicate; the inherited descriptor is closed). Returns
    /// the connection and the kind (`screen_reader` or `agent`). Every
    /// consumer must call it first in `main`. The process's own environment
    /// is left alone: changing it is unsound once threads run, and safe
    /// code may not.
    pub fn take_a11y_consumer() -> io::Result<(UnixStream, String)> {
        let fd = std::env::var(A11Y_FD_VAR).ok();
        let kind = std::env::var(A11Y_KIND_VAR).ok();
        crate::process::hide_from_children(&[A11Y_FD_VAR, A11Y_KIND_VAR]);
        let (fd, kind) = a11y_consumer_env(fd.as_deref(), kind.as_deref())?;
        Ok((take_inherited_stream(fd)?, kind))
    }

    /// Validates the consumer variables: the descriptor is always 3 and the
    /// kind one of the two consumers.
    pub fn a11y_consumer_env(
        fd: Option<&str>,
        kind: Option<&str>,
    ) -> io::Result<(crate::fd::RawFd, String)> {
        let invalid = |what| io::Error::new(io::ErrorKind::InvalidInput, what);
        if fd != Some("3") {
            return Err(invalid("CRYSTAL_A11Y_FD is not 3"));
        }
        match kind {
            Some(kind @ ("screen_reader" | "agent")) => Ok((3, kind.to_owned())),
            _ => Err(invalid("CRYSTAL_A11Y_KIND names no consumer")),
        }
    }
}

/// Anonymous shared memory suitable for `wl_shm` pools.
pub mod shm {
    use std::fs::File;
    use std::io;

    /// A read-write shared mapping of a descriptor range. Map only memory the
    /// process itself sized (its own memfds or DRM dumb buffers): a peer that
    /// truncates a mapped file would fault the mapping process.
    pub use crate::platform::shm::Mapping;

    /// Creates an anonymous, close-on-exec, resizable memory file.
    pub fn memfd(name: &str) -> io::Result<File> {
        crate::platform::shm::memfd(name)
    }

    /// Creates a close-on-exec memory file that [`seal`] can make immutable.
    pub fn sealable_memfd(name: &str) -> io::Result<File> {
        crate::platform::shm::sealable_memfd(name)
    }

    /// Seals a [`sealable_memfd`] against writes, shrinking, growing, and
    /// further seal changes. Fails while a writable mapping of it exists.
    pub fn seal(file: &File) -> io::Result<()> {
        crate::platform::shm::seal(file)
    }

    /// Whether `file` carries all four seals [`seal`] applies, so a peer that
    /// sent it can no longer change it. Descriptors that cannot be sealed
    /// (pipes, sockets, plain memfds) report `false`.
    pub fn is_sealed(file: &File) -> io::Result<bool> {
        crate::platform::shm::is_sealed(file)
    }

    /// Creates a sealed memfd holding exactly `bytes`, ready to send.
    pub fn sealed_memfd(name: &str, bytes: &[u8]) -> io::Result<File> {
        use crate::fs::FileExt;
        let file = sealable_memfd(name)?;
        file.write_all_at(bytes, 0)?;
        seal(&file)?;
        Ok(file)
    }

    /// Reads the first `size` bytes of a memfd a peer sent, with positioned
    /// I/O and no mapping. Refuses unless the file is sealed, `size` is at
    /// most `max`, and the file holds at least `size` bytes.
    pub fn read_sealed(file: &File, size: usize, max: usize) -> io::Result<Vec<u8>> {
        use crate::fs::FileExt;
        if size > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "sealed memfd too large",
            ));
        }
        if !is_sealed(file)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "memfd is not sealed",
            ));
        }
        if file.metadata()?.len() < size as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "sealed memfd too short",
            ));
        }
        let mut bytes = vec![0; size];
        file.read_exact_at(&mut bytes, 0)?;
        Ok(bytes)
    }

    /// Reads rows of `columns` pixels, `stride` bytes apart from `offset` in
    /// `file`, to the start of each `width`-pixel row of `pixels`, whose other
    /// pixels stay as they are. Positioned reads straight into `pixels`, many
    /// rows per call: a peer's memory is never mapped. Fails if the file is
    /// too short, with some rows possibly read.
    pub fn read_pixel_rows(
        file: &File,
        offset: u64,
        stride: usize,
        pixels: &mut [u32],
        width: usize,
        columns: usize,
    ) -> io::Result<()> {
        crate::platform::shm::read_pixel_rows(file, offset, stride, pixels, width, columns)
    }

    /// Zeroes `pixels`. Where they lie in a shared mapping (a memfd), whole
    /// pages are released instead of written: a transparent area that is
    /// cleared again takes no memory until something is drawn in it.
    pub fn zero_pixels(pixels: &mut [u32]) {
        crate::platform::shm::zero_pixels(pixels)
    }

    /// Creates a memfd holding `pixels` in native byte order, ready to share
    /// as a `wl_shm` pool, without an intermediate heap copy.
    pub fn pixel_memfd(name: &str, pixels: &[u32]) -> io::Result<File> {
        use crate::fd::AsFd;
        let file = memfd(name)?;
        let length = std::mem::size_of_val(pixels);
        file.set_len(length as u64)?;
        if length > 0 {
            let mut mapping = Mapping::new(file.as_fd(), length, 0)?;
            for (target, pixel) in mapping.bytes_mut().chunks_exact_mut(4).zip(pixels) {
                target.copy_from_slice(&pixel.to_ne_bytes());
            }
        }
        Ok(file)
    }
}

/// Blocking readiness waits and cross-thread wakeups.
///
/// Every Crystal loop sleeps here instead of polling on a timer, so an idle
/// desktop costs no CPU wakeups at all.
/// Cryptographically secure random bytes.
pub mod random {
    use std::io;

    /// Fills `bytes` from the kernel's random source, blocking only until
    /// it is first seeded at boot.
    pub fn fill(bytes: &mut [u8]) -> io::Result<()> {
        crate::platform::random::fill(bytes)
    }
}

/// Wiping secrets (typed passwords) from memory.
pub mod secret {
    use std::io::{self, Read};

    /// Overwrites `bytes` with zeros in a way the compiler may not remove,
    /// even when the buffer is never read again.
    pub fn zeroize(bytes: &mut [u8]) {
        for byte in bytes.iter_mut() {
            // SAFETY: `byte` is a valid, exclusive reference.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// Zeroes a buffer's whole allocation, the spare capacity past its
    /// length included, and empties it.
    fn wipe(bytes: &mut Vec<u8>) {
        let start = bytes.as_mut_ptr();
        for offset in 0..bytes.capacity() {
            // SAFETY: `offset` is inside the allocation, which `bytes`
            // owns exclusively; writing `u8`s needs no initialised memory.
            unsafe { std::ptr::write_volatile(start.add(offset), 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        bytes.clear();
    }

    /// Zeroes the spare capacity past a buffer's length (bytes just
    /// removed from its end).
    fn wipe_spare(bytes: &mut Vec<u8>) {
        let (len, capacity) = (bytes.len(), bytes.capacity());
        let start = bytes.as_mut_ptr();
        for offset in len..capacity {
            // SAFETY: as in `wipe`.
            unsafe { std::ptr::write_volatile(start.add(offset), 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// Zeroes `text`'s whole allocation, the spare capacity included, and
    /// empties it. For callers that may not use `unsafe`.
    pub fn wipe_text(text: &mut String) {
        // SAFETY: an empty string is valid UTF-8.
        wipe(unsafe { text.as_mut_vec() });
    }

    /// Zeroes the spare capacity past `text`'s length: the bytes an edit
    /// just shifted out of it.
    pub fn wipe_spare_text(text: &mut String) {
        // SAFETY: only bytes past the end change; the text stays UTF-8.
        wipe_spare(unsafe { text.as_mut_vec() });
    }

    /// Bytes that are wiped when dropped, for text not yet checked.
    struct Wiped(Vec<u8>);

    impl Drop for Wiped {
        fn drop(&mut self) {
            wipe(&mut self.0);
        }
    }

    /// A password or other secret text. Its memory is zeroed when it is
    /// dropped or cleared, and so is every buffer it outgrows, so no copy
    /// is left in freed memory. It cannot be cloned, and `Debug` prints no
    /// contents.
    ///
    /// A secret made [`with_limit`](Self::with_limit) holds its whole
    /// allocation from the start and never moves.
    pub struct SecretString {
        text: String,
        limit: usize,
    }

    impl SecretString {
        /// Takes ownership of `text` without copying it.
        pub fn new(text: String) -> Self {
            Self {
                text,
                limit: usize::MAX,
            }
        }

        /// An empty secret that holds at most `limit` bytes, allocated
        /// once.
        pub fn with_limit(limit: usize) -> Self {
            Self {
                text: String::with_capacity(limit),
                limit,
            }
        }

        pub fn as_str(&self) -> &str {
            &self.text
        }

        pub fn as_bytes(&self) -> &[u8] {
            self.text.as_bytes()
        }

        /// Length in bytes.
        pub fn len(&self) -> usize {
            self.text.len()
        }

        pub fn is_empty(&self) -> bool {
            self.text.is_empty()
        }

        /// Length in characters (what a password field draws as dots).
        pub fn char_count(&self) -> usize {
            self.text.chars().count()
        }

        /// Appends `ch`, or returns `false` and changes nothing when that
        /// would pass the limit.
        pub fn push(&mut self, ch: char) -> bool {
            let mut utf8 = [0; 4];
            self.push_str(ch.encode_utf8(&mut utf8))
        }

        /// Appends `text`, or returns `false` and changes nothing when that
        /// would pass the limit.
        pub fn push_str(&mut self, text: &str) -> bool {
            if text.len() > self.limit.saturating_sub(self.text.len()) {
                return false;
            }
            self.reserve(text.len());
            self.text.push_str(text);
            true
        }

        /// Makes room for `extra` bytes, moving to a larger buffer and
        /// wiping the old one rather than letting the allocator copy it.
        fn reserve(&mut self, extra: usize) {
            if self.text.capacity() - self.text.len() >= extra {
                return;
            }
            let wanted = (self.text.len() + extra)
                .max(self.text.capacity() * 2)
                .max(32)
                .min(self.limit.max(self.text.len() + extra));
            let mut grown = String::with_capacity(wanted);
            grown.push_str(&self.text);
            let old = std::mem::replace(&mut self.text, grown);
            drop(Wiped(old.into_bytes()));
        }

        /// Removes the last character and zeroes its bytes.
        pub fn pop(&mut self) -> Option<char> {
            let ch = self.text.pop()?;
            // SAFETY: only bytes past the end change; the text stays UTF-8.
            wipe_spare(unsafe { self.text.as_mut_vec() });
            Some(ch)
        }

        /// Zeroes and empties the secret, keeping its allocation.
        pub fn clear(&mut self) {
            // SAFETY: an empty string is valid UTF-8.
            wipe(unsafe { self.text.as_mut_vec() });
        }

        /// Moves the secret out, leaving an empty one with the same limit.
        pub fn take(&mut self) -> Self {
            let empty = if self.limit == usize::MAX {
                Self::default()
            } else {
                Self::with_limit(self.limit)
            };
            std::mem::replace(self, empty)
        }

        /// Reads one line of at most `limit` bytes into a buffer allocated
        /// once, without its line break. Bytes after the line break are
        /// read (up to the limit) and wiped. `InvalidInput` when the line
        /// is longer than `limit`, `InvalidData` when it is not UTF-8.
        pub fn read_line(reader: &mut impl Read, limit: usize) -> io::Result<Self> {
            let mut buffer = Wiped(vec![0; limit.saturating_add(1)]);
            let mut filled = 0;
            while filled < buffer.0.len() && !buffer.0[..filled].contains(&b'\n') {
                match reader.read(&mut buffer.0[filled..]) {
                    Ok(0) => break,
                    Ok(read) => filled += read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            let end = buffer.0[..filled]
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(filled);
            if end > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the secret is too long",
                ));
            }
            zeroize(&mut buffer.0[end..]);
            buffer.0.truncate(end);
            if std::str::from_utf8(&buffer.0).is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the secret is not UTF-8 text",
                ));
            }
            let bytes = std::mem::take(&mut buffer.0);
            // SAFETY: checked to be UTF-8 just above.
            let text = unsafe { String::from_utf8_unchecked(bytes) };
            Ok(Self { text, limit })
        }
    }

    impl Default for SecretString {
        fn default() -> Self {
            Self::new(String::new())
        }
    }

    impl std::fmt::Debug for SecretString {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SecretString([redacted])")
        }
    }

    impl Drop for SecretString {
        fn drop(&mut self) {
            self.clear();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn secrets_respect_their_limit_and_hide_in_debug() {
            let mut secret = SecretString::with_limit(4);
            let start = secret.as_str().as_ptr();
            assert!(secret.push('a') && secret.push('é') && secret.push('b'));
            assert!(!secret.push('c'));
            assert_eq!(secret.as_str(), "aéb");
            assert_eq!((secret.len(), secret.char_count()), (4, 3));
            assert_eq!(secret.as_str().as_ptr(), start, "never reallocated");
            assert_eq!(secret.pop(), Some('b'));
            assert_eq!(secret.as_str(), "aé");
            assert_eq!(format!("{secret:?}"), "SecretString([redacted])");
            let taken = secret.take();
            assert_eq!(taken.as_str(), "aé");
            assert!(secret.is_empty() && secret.push_str("wxyz"));
            secret.clear();
            assert!(secret.is_empty());

            let mut unlimited = SecretString::default();
            for _ in 0..100 {
                assert!(unlimited.push('x'));
            }
            assert_eq!(unlimited.len(), 100);
            assert_eq!(SecretString::new("pw".into()).as_bytes(), b"pw");
        }

        #[test]
        fn wiping_text_zeroes_its_whole_allocation() {
            let mut text = String::with_capacity(16);
            text.push_str("hunter2");
            text.truncate(3);
            wipe_spare_text(&mut text);
            let spare = |text: &mut String| {
                let (len, capacity, start) = (text.len(), text.capacity(), text.as_ptr());
                (len..capacity)
                    // SAFETY: inside the allocation, and every byte past the
                    // length was just written by a wipe.
                    .map(|i| unsafe { *start.add(i) })
                    .collect::<Vec<u8>>()
            };
            assert_eq!(text, "hun");
            assert!(spare(&mut text).iter().all(|&b| b == 0));
            wipe_text(&mut text);
            assert!(text.is_empty() && text.capacity() >= 16);
            assert!(spare(&mut text).iter().all(|&b| b == 0));
        }

        #[test]
        fn reads_one_bounded_line() {
            let read = |input: &[u8], limit| SecretString::read_line(&mut &input[..], limit);
            assert_eq!(read(b"hunter2\nrest", 16).unwrap().as_str(), "hunter2");
            assert_eq!(read(b"hunter2", 16).unwrap().as_str(), "hunter2");
            assert_eq!(read(b"12345\n", 5).unwrap().as_str(), "12345");
            assert_eq!(read(b"", 5).unwrap().as_str(), "");
            assert_eq!(
                read(b"123456\n", 5).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(
                read(b"\xff\n", 5).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}

/// The Secret Service's encrypted transfer session,
/// `dh-ietf1024-sha256-aes128-cbc-pkcs7`: a Diffie-Hellman exchange in the
/// 1024-bit MODP group (RFC 2409 group 2), HKDF-SHA256 with no salt and no
/// info to a 16-byte key, then AES-128-CBC with PKCS#7 padding and a random
/// IV per secret. Keyring clients open it with `OpenSession` so secrets
/// never cross the bus in the clear.
///
/// The cryptography comes from RustCrypto crates this crate alone depends on
/// (crystal-acceptance's `SYS_ONLY_PACKAGES`); callers see only these
/// types. Private exponents and session keys are zeroed when dropped, and
/// so are the shared secret and the cipher and hash states once used.
pub mod secret_session {
    pub use crate::platform::secret_session::{KeyPair, SessionKey};

    /// The algorithm name `OpenSession` takes.
    pub const ALGORITHM: &str = "dh-ietf1024-sha256-aes128-cbc-pkcs7";
    /// Bytes in a public key as this side sends it (the prime's length).
    pub const PUBLIC_KEY_LEN: usize = 128;
    /// Bytes in the AES-128 session key.
    pub const KEY_LEN: usize = 16;
    /// Bytes in an AES block, and so in an IV.
    pub const BLOCK_LEN: usize = 16;

    /// One encrypted secret: the `parameters` and `value` of a Secret
    /// Service `(oayays)` secret.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Encrypted {
        pub iv: [u8; BLOCK_LEN],
        pub ciphertext: Vec<u8>,
    }
}

/// Test support: a global allocator that counts allocations.
pub mod alloc {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// The system allocator, counting allocations and reallocations while
    /// [`Self::start`] is in effect. Install it with `#[global_allocator]`.
    pub struct CountingAllocator {
        counting: AtomicBool,
        count: AtomicUsize,
    }

    impl CountingAllocator {
        pub const fn new() -> Self {
            Self {
                counting: AtomicBool::new(false),
                count: AtomicUsize::new(0),
            }
        }

        /// Starts counting from zero.
        pub fn start(&self) {
            self.count.store(0, Ordering::SeqCst);
            self.counting.store(true, Ordering::SeqCst);
        }

        /// Stops counting and returns the allocations since [`Self::start`].
        pub fn stop(&self) -> usize {
            self.counting.store(false, Ordering::SeqCst);
            self.count.load(Ordering::SeqCst)
        }

        fn note(&self) {
            if self.counting.load(Ordering::Relaxed) {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    impl Default for CountingAllocator {
        fn default() -> Self {
            Self::new()
        }
    }

    // SAFETY: every call is forwarded unchanged to the system allocator.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            self.note();
            // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: `ptr` came from this allocator, i.e. from `System`.
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            self.note();
            // SAFETY: as in `dealloc`, with the caller's `realloc` contract.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }
}

pub mod poll {
    use crate::fd::BorrowedFd;
    use std::io;
    use std::time::Duration;

    /// A pollable counter another thread can signal. Wakes coalesce: many
    /// `wake` calls before one `drain` produce a single readiness event.
    pub use crate::platform::poll::Waker;

    /// Most descriptors one [`wait`] call accepts.
    pub const MAX_FDS: usize = 512;

    /// One descriptor watched for readability, writability, or both
    /// (hang-up and error count as ready, so the owner observes the failure
    /// on its next read or write).
    pub struct PollFd<'a> {
        pub(crate) fd: BorrowedFd<'a>,
        pub(crate) readable: bool,
        pub(crate) writable: bool,
        /// Urgent data or a changed kernel attribute (`POLLPRI` on Linux).
        pub(crate) priority: bool,
        pub(crate) ready: bool,
    }

    impl<'a> PollFd<'a> {
        pub fn readable(fd: BorrowedFd<'a>) -> Self {
            Self {
                fd,
                readable: true,
                writable: false,
                priority: false,
                ready: false,
            }
        }

        /// Ready only when the kernel attribute behind `fd` changed (a
        /// sysfs file such as [`crate::vt::ActiveVtWatch`]), which is
        /// always readable; reading it again re-arms the notification.
        pub fn attribute_changed(fd: BorrowedFd<'a>) -> Self {
            Self {
                readable: false,
                priority: true,
                ..Self::readable(fd)
            }
        }

        /// Ready only when the other end hung up or failed, for an owner that
        /// leaves its input waiting for now.
        pub fn hung_up(fd: BorrowedFd<'a>) -> Self {
            Self {
                readable: false,
                ..Self::readable(fd)
            }
        }

        /// Also ready when a write would not block. Only for while output is
        /// queued: an idle descriptor is almost always writable.
        pub fn readable_or_writable(fd: BorrowedFd<'a>) -> Self {
            Self {
                writable: true,
                ..Self::readable(fd)
            }
        }

        /// Ready only when a write would not block, for a descriptor whose
        /// owner never reads it: unread input must not keep it ready. As
        /// above, only for while output is queued.
        pub fn writable(fd: BorrowedFd<'a>) -> Self {
            Self {
                readable: false,
                ..Self::readable_or_writable(fd)
            }
        }

        pub fn is_ready(&self) -> bool {
            self.ready
        }
    }

    /// Sleeps until a descriptor is ready or `timeout` elapses (`None` waits
    /// forever). Returns the number of ready descriptors; zero means the
    /// timeout expired or a signal interrupted the wait.
    pub fn wait(fds: &mut [PollFd<'_>], timeout: Option<Duration>) -> io::Result<usize> {
        crate::platform::poll::wait(fds, timeout)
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

    /// Lets `pipe` (either end) hold up to about `bytes` before its writer
    /// waits, so large data takes few wakeups. A limit the system refuses
    /// is an error and leaves the pipe as it was.
    pub fn set_capacity(pipe: crate::fd::BorrowedFd<'_>, bytes: usize) -> io::Result<()> {
        crate::platform::pipe::set_capacity(pipe, bytes)
    }

    /// A pipe or socket another process handed over, written without ever
    /// blocking, whatever that process does to its own copy of the
    /// descriptor. [`PeerWriter::new`] gives any other descriptor back.
    pub use crate::platform::pipe::PeerWriter;
}

/// Process identity and descriptor inheritance.
pub mod process {
    use crate::fd::{BorrowedFd, RawFd};
    use std::io;
    use std::process::{Child, Command};

    /// Variables every later child gets (`Some`) or loses (`None`) on top of
    /// this process's environment, for settings that change while it runs
    /// (the system proxy). The process's own environment is left alone:
    /// changing it is unsound once threads run.
    static CHILD_ENVIRONMENT: std::sync::Mutex<Vec<(String, Option<String>)>> =
        std::sync::Mutex::new(Vec::new());

    /// Replaces the variables [`spawn`] and [`spawn_with_fd`] give children.
    pub fn set_child_environment(variables: Vec<(String, Option<String>)>) {
        if let Ok(mut current) = CHILD_ENVIRONMENT.lock() {
            *current = variables;
        }
    }

    /// Adds `names` to the variables children lose, keeping the rest.
    pub(crate) fn hide_from_children(names: &[&str]) {
        if let Ok(mut current) = CHILD_ENVIRONMENT.lock() {
            for name in names {
                current.retain(|(set, _)| set != name);
                current.push(((*name).to_owned(), None));
            }
        }
    }

    /// Applies [`set_child_environment`]'s variables to `command`, for
    /// children started another way (`Command::output`). A variable the
    /// command sets itself wins.
    pub fn apply_child_environment(command: &mut Command) {
        let Ok(variables) = CHILD_ENVIRONMENT.lock() else {
            return;
        };
        for (name, value) in variables.iter() {
            if command.get_envs().any(|(set, _)| set == name.as_str()) {
                continue;
            }
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
    }

    /// Spawns `command` with an unblocked signal mask so children never inherit
    /// [`crate::signal::SignalStream`]'s blocked signals.
    pub fn spawn(command: &mut Command) -> io::Result<Child> {
        apply_child_environment(command);
        crate::platform::process::spawn(command)
    }

    /// Spawns `command` with an unblocked signal mask and `fd` duplicated into
    /// the child at `target`, inheritable across `exec` (also when `fd`
    /// already is descriptor `target`).
    pub fn spawn_with_fd(
        command: &mut Command,
        fd: BorrowedFd<'_>,
        target: RawFd,
    ) -> io::Result<Child> {
        apply_child_environment(command);
        crate::platform::process::spawn_with_fd(command, fd, target)
    }

    /// Spawns `command` with an unblocked signal mask and `fds` duplicated
    /// into the child at descriptors 3, 4, and on, in order, inheritable
    /// across `exec`. At most 16. Linux only: its one user is XWayland.
    #[cfg(target_os = "linux")]
    pub fn spawn_with_fds(command: &mut Command, fds: &[BorrowedFd<'_>]) -> io::Result<Child> {
        apply_child_environment(command);
        crate::platform::process::spawn_with_fds(command, fds)
    }

    /// Limits for a helper that parses untrusted input, started with
    /// [`spawn_confined`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Confinement {
        /// Address space (`RLIMIT_AS`), in bytes.
        pub memory_bytes: u64,
        /// CPU time (`RLIMIT_CPU`), in seconds; a second more kills it.
        pub cpu_seconds: u64,
        /// Largest file it may write (`RLIMIT_FSIZE`), in bytes.
        pub file_bytes: u64,
        /// Open descriptors (`RLIMIT_NOFILE`).
        pub open_files: u64,
        /// Also set `no_new_privs` and, where the kernel allows unprivileged
        /// user namespaces, move the child into new user and network
        /// namespaces (its own uid, no network). Leave it off for a child
        /// that sets up its own sandbox, such as `bwrap`.
        pub isolate: bool,
    }

    /// Spawns `command` like [`spawn`], confined for untrusted input: a
    /// new session (no controlling terminal), no core dumps, and the
    /// [`Confinement`] limits. Unlike [`spawn`] it adds none of
    /// [`set_child_environment`]'s variables: clear the environment on
    /// `command` and set only what the child needs.
    pub fn spawn_confined(command: &mut Command, limits: Confinement) -> io::Result<Child> {
        crate::platform::process::spawn_confined(command, limits)
    }

    /// Real user ID of the calling process.
    pub fn user_id() -> u32 {
        crate::platform::process::user_id()
    }

    /// A descriptor that becomes readable when `child` exits, so supervisors
    /// can sleep instead of polling `try_wait`.
    pub fn exit_notifier(child: &Child) -> io::Result<crate::fd::OwnedFd> {
        crate::platform::process::exit_notifier(child)
    }

    /// Makes the allocator give large blocks (pixel buffers, whole surfaces)
    /// back to the system as soon as they are freed, instead of keeping them
    /// for reuse. Call once at startup, before other threads exist.
    pub fn return_large_allocations() -> io::Result<()> {
        crate::platform::process::return_large_allocations()
    }

    /// Returns free pages from the process heap to the OS when supported.
    /// Safe to call after freeing large transient state (wallpapers, closed
    /// panels, disconnected clients); no-op where unsupported.
    pub fn trim_heap() {
        crate::platform::process::trim_heap()
    }

    /// Control signals sent to another process by task managers (`crystal-quartz`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ProcessSignal {
        /// Request graceful shutdown (`SIGTERM`).
        Terminate,
        /// Force immediate termination (`SIGKILL`).
        Kill,
        /// Pause execution (`SIGSTOP`).
        Stop,
        /// Resume paused execution (`SIGCONT`).
        Continue,
    }

    /// Delivers `signal` to process `pid` (must be positive). Only for a
    /// pid that cannot have been reused: an unreaped child of this
    /// process. For a pid read from a process list, use
    /// [`signal_process_started`].
    pub fn signal_process(pid: u32, signal: ProcessSignal) -> io::Result<()> {
        crate::platform::process::signal_process(pid, signal)
    }

    /// Delivers `signal` to process `pid` only if it is still the process
    /// that started at `start_ticks` (see
    /// [`crate::system::ProcessInfo::start_ticks`]). The process is pinned
    /// with a pidfd before its start time is checked, so a pid reused since
    /// the list was read is never signalled. Fails with `NotFound` when the
    /// process has exited or the pid now names another one.
    pub fn signal_process_started(
        pid: u32,
        start_ticks: u64,
        signal: ProcessSignal,
    ) -> io::Result<()> {
        crate::platform::process::signal_process_started(pid, start_ticks, signal)
    }

    /// Number of efficiency cores reported on a hybrid CPU (0 on homogeneous CPUs).
    pub fn efficiency_core_count() -> usize {
        crate::platform::process::efficiency_core_count()
    }

    /// Pins the calling thread/process to efficiency cores when the host has a
    /// hybrid CPU topology (Intel E-cores or ARM big.LITTLE), saving the
    /// original affinity mask so children spawned via [`spawn`],
    /// [`spawn_with_fd`], or [`crate::pty::Pty::spawn`] restore full P+E core
    /// access. Returns `Ok(true)` when affinity was narrowed, `Ok(false)` on
    /// homogeneous CPUs or when `CRYSTAL_NO_ECORE_PIN` is set.
    pub fn prefer_efficiency_cores() -> io::Result<bool> {
        crate::platform::process::prefer_efficiency_cores()
    }

    /// Raises the soft limit on open descriptors to the hard limit, so a
    /// server holding many clients' descriptors does not run out at the
    /// conventional 1024. Children spawned through [`spawn`],
    /// [`spawn_with_fd`], [`spawn_with_fds`], or [`crate::pty::Pty::spawn`]
    /// get the limit from before. Returns the soft limit now in force.
    pub fn raise_open_file_limit() -> io::Result<u64> {
        crate::platform::process::raise_open_file_limit()
    }

    /// Sets the calling thread's timer slack so the kernel can coalesce idle
    /// timer wakeups with nearby interrupts.
    pub fn set_timer_slack(slack: std::time::Duration) -> io::Result<()> {
        crate::platform::process::set_timer_slack(slack)
    }

    /// How a running process was launched, discovered from process metadata
    /// (such as `/proc/<pid>/environ` and `/proc/<pid>/exe` on Linux).
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct ProcessOrigin {
        /// Path to the `.AppImage` file (`APPIMAGE` environment variable).
        pub appimage: Option<String>,
        /// Mounted AppDir path (`APPDIR` environment variable) while running.
        pub appdir: Option<String>,
        /// Flatpak application ID (`FLATPAK_ID` environment variable).
        pub flatpak_id: Option<String>,
        /// Resolved executable path when not inside a temporary mount.
        pub executable: Option<String>,
    }

    /// Inspects `pid` to discover its launch origin (AppImage, Flatpak, or
    /// executable path). Returns an empty [`ProcessOrigin`] when unavailable.
    ///
    /// `appimage`, `appdir` and `flatpak_id` come from the process's own
    /// environment, which it controls: use them only for presentation
    /// (taskbar grouping, icons), never to grant anything. A spoof then only
    /// mis-groups. Only `executable` is checked against `/proc/<pid>/exe`.
    pub fn launch_origin(pid: u32) -> ProcessOrigin {
        crate::platform::process::launch_origin(pid)
    }

    /// The parent of process `pid`, or `None` when it is gone or unknown.
    pub fn parent_pid(pid: u32) -> Option<u32> {
        crate::platform::process::parent_pid(pid)
    }

    /// The short command name process `pid` gave itself (Linux `comm`, at
    /// most 15 bytes), or `None` when it is gone or unknown. The process
    /// chooses it: a hint for people, never an identity.
    pub fn name(pid: u32) -> Option<String> {
        crate::platform::process::name(pid)
    }
}

/// X11 display sockets, held until an X server started on demand takes
/// them over (`-listenfd`). Linux only: X11 is Linux's legacy, and LunaOS
/// builds none of this (no stub, nothing to port).
#[cfg(target_os = "linux")]
pub mod x11 {
    /// A claimed display `:N`: its lock file and listening sockets (a path
    /// in `/tmp/.X11-unix` and, where the OS has one, an abstract name).
    /// Dropping it removes the lock and socket files.
    ///
    /// - `bind() -> io::Result<X11Sockets>` claims the lowest free display,
    ///   replacing a lock whose server is gone.
    /// - `display(&self) -> u32` is `N`.
    /// - `listeners(&self) -> &[UnixListener]` are readable once a client
    ///   connects; nothing accepts on them here.
    /// - `has_clients(&self) -> io::Result<bool>`: whether any client is
    ///   connected, or waiting to be accepted.
    pub use crate::platform::x11::X11Sockets;
}

/// Process signals delivered as a readable descriptor.
pub mod signal {
    /// Signals Crystal handles synchronously.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Signal {
        Hangup,
        Interrupt,
        Terminate,
        /// Virtual-terminal release request.
        User1,
        /// Virtual-terminal acquire notification.
        User2,
    }

    /// Blocks the listed signals for the calling thread and receives them
    /// from a nonblocking descriptor instead. Create it before spawning
    /// threads so every thread inherits the blocked mask; spawn child
    /// processes through [`crate::process::spawn`] or
    /// [`crate::process::spawn_with_fd`] so they start with an unblocked mask.
    pub use crate::platform::signal::SignalStream;
}

/// Direct DRM/KMS scan-out with dumb buffers and the cursor plane.
pub mod drm {
    pub use crate::platform::drm::{
        Card, CrtcState, Cursor, Framebuffer, Output, SyncobjDevice, SyncobjTimeline,
    };

    /// A completed page flip: when the new frame began to scan out
    /// (`CLOCK_MONOTONIC`, stamped by the kernel at vblank) and the
    /// display's vblank count then, on which CRTC (0: a kernel too old
    /// to say).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Flip {
        pub time: std::time::Duration,
        pub sequence: u32,
        pub crtc: u32,
    }

    /// HDR static metadata sent to the display with an HDR signal
    /// (`HDR_OUTPUT_METADATA`); the primaries are always BT.2020.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct HdrMetadata {
        /// Mastering display maximum luminance, cd/m².
        pub max_luminance: u16,
        /// Mastering display minimum luminance, 0.0001 cd/m².
        pub min_luminance: u16,
        /// Maximum content light level, cd/m².
        pub max_cll: u16,
        /// Maximum frame-average light level, cd/m².
        pub max_fall: u16,
    }
}

/// GPU rendering through Vulkan, loaded at run time (no link-time
/// dependency): images, dma-buf import and export, fixed-layout pipelines,
/// and frames that end in a pollable sync_file. See `linux/gpu.rs`.
pub mod gpu {
    use crate::fd::{BorrowedFd, OwnedFd};

    pub use crate::platform::gpu::{
        Device, Frame, Image, PUSH_BYTES, Pipeline, read_fence, write_fence,
    };

    /// `DRM_FORMAT_MOD_LINEAR`.
    pub const MODIFIER_LINEAR: u64 = 0;
    /// `DRM_FORMAT_MOD_INVALID`: the producer chose a layout implicitly.
    pub const MODIFIER_INVALID: u64 = (1 << 56) - 1;

    /// The pixel formats Crystal renders, samples, and accepts from
    /// clients, named after their DRM fourcc codes. The 10-bit formats are
    /// Pixel format for GPU images, client dma-bufs, and HDR scan-out.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Format {
        Argb8888,
        Xrgb8888,
        Abgr8888,
        Xbgr8888,
        Argb2101010,
        Xrgb2101010,
        Abgr2101010,
        Xbgr2101010,
        Abgr16161616f,
        Xbgr16161616f,
    }

    impl Format {
        /// Formats clients may share as dma-bufs.
        pub const ALL: [Self; 10] = [
            Self::Argb8888,
            Self::Xrgb8888,
            Self::Abgr8888,
            Self::Xbgr8888,
            Self::Argb2101010,
            Self::Xrgb2101010,
            Self::Abgr2101010,
            Self::Xbgr2101010,
            Self::Abgr16161616f,
            Self::Xbgr16161616f,
        ];

        /// The DRM fourcc code.
        pub const fn fourcc(self) -> u32 {
            let code = match self {
                Self::Argb8888 => *b"AR24",
                Self::Xrgb8888 => *b"XR24",
                Self::Abgr8888 => *b"AB24",
                Self::Xbgr8888 => *b"XB24",
                Self::Argb2101010 => *b"AR30",
                Self::Xrgb2101010 => *b"XR30",
                Self::Abgr2101010 => *b"AB30",
                Self::Xbgr2101010 => *b"XB30",
                Self::Abgr16161616f => *b"AB4H",
                Self::Xbgr16161616f => *b"XB4H",
            };
            u32::from_le_bytes(code)
        }

        pub fn from_fourcc(fourcc: u32) -> Option<Self> {
            Self::ALL
                .into_iter()
                .find(|format| format.fourcc() == fourcc)
        }

        /// Bytes per pixel.
        pub const fn bytes_per_pixel(self) -> usize {
            match self {
                Self::Abgr16161616f | Self::Xbgr16161616f => 8,
                _ => 4,
            }
        }

        /// The alpha channel is padding and must be read as opaque.
        pub const fn opaque(self) -> bool {
            matches!(
                self,
                Self::Xrgb8888
                    | Self::Xbgr8888
                    | Self::Xrgb2101010
                    | Self::Xbgr2101010
                    | Self::Xbgr16161616f
            )
        }
    }

    /// A part of one image copied into another.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CopiedPart {
        /// Its top left corner in the source.
        pub from: (u32, u32),
        /// Its top left corner in the target.
        pub to: (u32, u32),
        pub size: (u32, u32),
    }

    /// How a pipeline writes into its target.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Blend {
        /// The shader output replaces the target.
        Replace,
        /// Premultiplied source-over.
        Over,
    }

    /// One plane of a dma-buf.
    #[derive(Debug)]
    pub struct DmabufPlane {
        pub fd: OwnedFd,
        pub offset: u32,
        pub stride: u32,
    }

    /// A dma-buf owned by Crystal (exported for scan-out, or received from a
    /// client and kept).
    #[derive(Debug)]
    pub struct Dmabuf {
        pub width: u32,
        pub height: u32,
        pub format: Format,
        pub modifier: u64,
        pub planes: Vec<DmabufPlane>,
    }

    impl Dmabuf {
        pub fn borrow(&self) -> DmabufRef<'_> {
            DmabufRef {
                width: self.width,
                height: self.height,
                format: self.format,
                modifier: self.modifier,
                planes: self
                    .planes
                    .iter()
                    .map(|plane| {
                        (
                            std::os::fd::AsFd::as_fd(&plane.fd),
                            plane.offset,
                            plane.stride,
                        )
                    })
                    .collect(),
            }
        }
    }

    /// A borrowed view of a dma-buf: `(descriptor, offset, stride)` per
    /// plane.
    #[derive(Debug)]
    pub struct DmabufRef<'a> {
        pub width: u32,
        pub height: u32,
        pub format: Format,
        pub modifier: u64,
        pub planes: Vec<(BorrowedFd<'a>, u32, u32)>,
    }
}

/// Input sessions (`libinput` on Linux) and raw kernel evdev devices.
pub mod input {
    pub use crate::platform::input::{InputDevice, InputSession, open_seat_device, revoke_device};
    pub use broker::{
        BrokerReader, BrokerRequest, reply_broker_open, take_inherited_device_broker,
        use_device_broker,
    };

    /// Evdev devices from a root-owned broker instead of the device nodes.
    ///
    /// Crystal's per-session greeter worker (root) opens `/dev/input/event*`
    /// for the compositor of its session while that session's VT is on
    /// screen, and revokes (`EVIOCREVOKE`) every descriptor it handed out
    /// when another VT comes up. So the session's user needs no access to
    /// the device nodes (no `uaccess`, no `input` group), and a descriptor
    /// stops working on a switch. A process that has a broker connection
    /// ([`use_device_broker`]) opens every evdev device through it:
    /// [`InputSession`] and [`InputDevice::open`] alike.
    ///
    /// Wire format, over a stream socket (no message boundaries: the broker
    /// reads with a [`BrokerReader`]): the request is an op byte (`o` open,
    /// `c` closed), a length byte, and the path; the reply to `o` is a
    /// status byte (0 ok, with the descriptor attached; 1 error) and the
    /// errno as a little-endian `i32`. `c` has no reply.
    pub(crate) mod broker {
        use crate::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
        use crate::net::UnixStream;
        use std::io;
        use std::path::{Path, PathBuf};
        use std::sync::{Mutex, PoisonError};
        use std::time::Duration;

        const OPEN: u8 = b'o';
        const CLOSED: u8 = b'c';
        /// How long an open may wait for the broker (a real deadline: a
        /// stuck broker must not hang the compositor).
        const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
        /// Longest device path in a request.
        const MAX_PATH: usize = 128;

        struct Broker {
            stream: UnixStream,
            /// Descriptors it gave out and their paths, for `c`.
            open: Vec<(RawFd, PathBuf)>,
        }

        static BROKER: Mutex<Option<Broker>> = Mutex::new(None);

        /// The variable that names the inherited broker descriptor.
        const ENV: &str = "CRYSTAL_INPUT_FD";

        /// Takes the broker connection this process inherited from
        /// Crystal's greeter worker (`CRYSTAL_INPUT_FD=3`) and removes the
        /// variable, so that programs this process starts neither inherit
        /// the descriptor nor look for it. `false` when there is none (any
        /// other display manager: the device nodes are opened directly).
        /// Call it first in `main`, before any other thread starts.
        pub fn take_inherited_device_broker() -> io::Result<bool> {
            if std::env::var_os(ENV).is_none() {
                return Ok(false);
            }
            let inherited = std::env::var(ENV).as_deref() == Ok("3");
            // SAFETY: called at the start of `main`, before other threads
            // exist, as documented above.
            unsafe { std::env::remove_var(ENV) };
            if !inherited {
                return Ok(false);
            }
            use_device_broker(crate::net::take_inherited_stream(3)?);
            Ok(true)
        }

        /// From now on this process opens evdev devices only through
        /// `stream`, a connection to the broker.
        pub fn use_device_broker(stream: UnixStream) {
            *BROKER.lock().unwrap_or_else(PoisonError::into_inner) = Some(Broker {
                stream,
                open: Vec::new(),
            });
        }

        fn request(op: u8, path: &Path) -> io::Result<Vec<u8>> {
            let bytes = path.as_os_str().as_encoded_bytes();
            if bytes.len() > MAX_PATH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "device path too long",
                ));
            }
            let mut message = Vec::with_capacity(2 + bytes.len());
            message.extend([op, bytes.len() as u8]);
            message.extend_from_slice(bytes);
            Ok(message)
        }

        /// Opens `path` through the broker; `None` when this process has
        /// none (it then opens the node itself).
        pub(crate) fn open(path: &Path) -> Option<io::Result<OwnedFd>> {
            let mut guard = BROKER.lock().unwrap_or_else(PoisonError::into_inner);
            let broker = guard.as_mut()?;
            Some((|| {
                // A reply that came after its open timed out would otherwise
                // answer this one with another device.
                loop {
                    let mut fds = [crate::poll::PollFd::readable(broker.stream.as_fd())];
                    if crate::poll::wait(&mut fds, Some(Duration::ZERO))? == 0 {
                        break;
                    }
                    let mut stale = [0u8; 5];
                    let mut received = Vec::new();
                    if crate::net::recv_with_fds(&broker.stream, &mut stale, &mut received)?.bytes
                        == 0
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "the input device broker went away",
                        ));
                    }
                }
                crate::net::send(&broker.stream, &request(OPEN, path)?)?;
                let mut fds = [crate::poll::PollFd::readable(broker.stream.as_fd())];
                if crate::poll::wait(&mut fds, Some(ANSWER_TIMEOUT))? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the input device broker did not answer",
                    ));
                }
                let mut reply = [0u8; 5];
                let mut received = Vec::new();
                let read = crate::net::recv_with_fds(&broker.stream, &mut reply, &mut received)?;
                if read.bytes == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "the input device broker went away",
                    ));
                }
                let errno = i32::from_le_bytes([reply[1], reply[2], reply[3], reply[4]]);
                match (reply[0], received.pop()) {
                    (0, Some(fd)) if read.bytes == reply.len() => {
                        broker.open.push((fd.as_raw_fd(), path.to_path_buf()));
                        Ok(fd)
                    }
                    _ => Err(io::Error::from_raw_os_error(errno.max(1))),
                }
            })())
        }

        /// The descriptor `fd` from the broker is being closed.
        pub(crate) fn closed(fd: RawFd) {
            let mut guard = BROKER.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(broker) = guard.as_mut() else {
                return;
            };
            if let Some(index) = broker.open.iter().position(|(open, _)| *open == fd) {
                let (_, path) = broker.open.swap_remove(index);
                if let Ok(message) = request(CLOSED, &path) {
                    let _ = crate::net::send(&broker.stream, &message);
                }
            }
        }

        /// What a broker client asked.
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum BrokerRequest {
            /// Open this device and send its descriptor.
            Open(PathBuf),
            /// The client closed its descriptor of this device.
            Closed(PathBuf),
        }

        /// The broker side of the connection. The stream keeps no message
        /// boundaries and `c` gets no reply, so a client's `c` and its next
        /// `o` often arrive in one read; this keeps the bytes of a request
        /// that has not fully arrived until the rest comes.
        #[derive(Debug, Default)]
        pub struct BrokerReader {
            /// At most one partial request (`2 + MAX_PATH` bytes) between
            /// reads.
            pending: Vec<u8>,
        }

        impl BrokerReader {
            /// Reads what the client sent (one `recv`: call it when the
            /// stream is readable) and returns the complete requests in it,
            /// oldest first; `None` once the client closed its end. A
            /// malformed request is an error.
            pub fn read(&mut self, stream: &UnixStream) -> io::Result<Option<Vec<BrokerRequest>>> {
                let mut buffer = [0u8; 4 * (2 + MAX_PATH)];
                let mut fds = Vec::new();
                let read = crate::net::recv_with_fds(stream, &mut buffer, &mut fds)?.bytes;
                if read == 0 {
                    return Ok(None);
                }
                self.pending.extend_from_slice(&buffer[..read]);
                let bad = || io::Error::new(io::ErrorKind::InvalidData, "bad broker request");
                let mut requests = Vec::new();
                let mut start = 0;
                while let [op, length, rest @ ..] = &self.pending[start..] {
                    let length = usize::from(*length);
                    if !matches!(*op, OPEN | CLOSED) || length == 0 || length > MAX_PATH {
                        return Err(bad());
                    }
                    let Some(bytes) = rest.get(..length) else {
                        break;
                    };
                    let path = crate::platform::fs::path_from_bytes(bytes.to_vec());
                    requests.push(if *op == OPEN {
                        BrokerRequest::Open(path)
                    } else {
                        BrokerRequest::Closed(path)
                    });
                    start += 2 + length;
                }
                self.pending.drain(..start);
                Ok(Some(requests))
            }
        }

        /// Answers an `Open`: the descriptor, or why not.
        pub fn reply_broker_open(
            stream: &UnixStream,
            result: Result<BorrowedFd<'_>, &io::Error>,
        ) -> io::Result<()> {
            match result {
                Ok(fd) => crate::net::send_with_fd(stream, &[0, 0, 0, 0, 0], fd).map(|_| ()),
                Err(error) => {
                    // EACCES when the error carries no errno.
                    let errno = error.raw_os_error().unwrap_or(13);
                    let mut reply = [1u8; 5];
                    reply[1..].copy_from_slice(&errno.to_le_bytes());
                    crate::net::send(stream, &reply).map(|_| ())
                }
            }
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn requests_round_trip_and_errors_carry_errno() {
                let (client, server) = UnixStream::pair().unwrap();
                let mut reader = BrokerReader::default();
                let path = Path::new("/dev/input/event3");
                crate::net::send(&client, &request(OPEN, path).unwrap()).unwrap();
                assert_eq!(
                    reader.read(&server).unwrap(),
                    Some(vec![BrokerRequest::Open(path.into())])
                );
                crate::net::send(&client, &request(CLOSED, path).unwrap()).unwrap();
                assert_eq!(
                    reader.read(&server).unwrap(),
                    Some(vec![BrokerRequest::Closed(path.into())])
                );
                crate::net::send(&client, &[b'x', 1, b'a']).unwrap();
                assert!(reader.read(&server).is_err());
                let denied = io::Error::from_raw_os_error(13);
                reply_broker_open(&server, Err(&denied)).unwrap();
                let mut reply = [0u8; 5];
                let mut fds = Vec::new();
                crate::net::recv_with_fds(&client, &mut reply, &mut fds).unwrap();
                assert_eq!(reply, [1, 13, 0, 0, 0]);
                drop(client);
                assert_eq!(BrokerReader::default().read(&server).unwrap(), None);
            }

            /// libinput closes a device it cannot use and opens the next
            /// at once: the `c` and the `o` arrive in one read, and a
            /// request can be split across two.
            #[test]
            fn requests_that_arrive_together_or_split_are_all_served() {
                let (client, server) = UnixStream::pair().unwrap();
                let mut reader = BrokerReader::default();
                let closed = Path::new("/dev/input/event4");
                let opened = Path::new("/dev/input/event5");
                let mut both = request(CLOSED, closed).unwrap();
                both.extend(request(OPEN, opened).unwrap());
                crate::net::send(&client, &both).unwrap();
                assert_eq!(
                    reader.read(&server).unwrap(),
                    Some(vec![
                        BrokerRequest::Closed(closed.into()),
                        BrokerRequest::Open(opened.into()),
                    ])
                );
                let split = request(OPEN, opened).unwrap();
                crate::net::send(&client, &split[..5]).unwrap();
                assert_eq!(reader.read(&server).unwrap(), Some(Vec::new()));
                crate::net::send(&client, &split[5..]).unwrap();
                assert_eq!(
                    reader.read(&server).unwrap(),
                    Some(vec![BrokerRequest::Open(opened.into())])
                );
            }
        }
    }

    /// High-level pointer and touchpad preferences applied to seat devices.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct InputConfig {
        /// Wheel and two-finger scrolling move content with the fingers.
        pub natural_scroll: bool,
        /// Two-finger touchpad scrolling gesture (off by default; touchpads
        /// that offer edge scrolling scroll along their edge instead).
        pub two_finger_scroll: bool,
        /// Tap-to-click (on by default).
        pub tap_to_click: bool,
        /// Multi-finger clickfinger instead of clickpad button areas (off by default).
        pub clickfinger: bool,
    }

    impl Default for InputConfig {
        fn default() -> Self {
            Self {
                natural_scroll: false,
                two_finger_scroll: false,
                tap_to_click: true,
                clickfinger: false,
            }
        }
    }

    /// What produced a scroll (`wl_pointer.axis_source`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum ScrollSource {
        /// A mouse wheel, in clicks.
        #[default]
        Wheel,
        /// Fingers on a touchpad; ends with a stop.
        Finger,
        /// A continuous device such as a trackpoint's button scrolling.
        Continuous,
        /// A tilting wheel (sideways click).
        WheelTilt,
    }

    impl ScrollSource {
        /// The `wl_pointer.axis_source` value.
        pub fn wayland(self) -> u32 {
            match self {
                Self::Wheel => 0,
                Self::Finger => 1,
                Self::Continuous => 2,
                Self::WheelTilt => 3,
            }
        }
    }

    /// One translated event from an [`InputSession`].
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum SeatEvent {
        Key {
            key: u16,
            pressed: bool,
        },
        PointerMotion {
            dx: f64,
            dy: f64,
        },
        PointerButton {
            button: u32,
            pressed: bool,
        },
        /// Wayland axis (0 = vertical, 1 = horizontal) in logical scroll pixels.
        PointerAxis {
            axis: u32,
            value: f64,
            source: ScrollSource,
            /// Wheel clicks in 120ths (`wl_pointer.axis_value120`); 0 for
            /// finger and continuous scrolling.
            v120: f64,
        },
        /// Finger or continuous scrolling on `axis` stopped (the fingers
        /// lifted), so a client may start kinetic scrolling.
        PointerAxisStop {
            axis: u32,
            source: ScrollSource,
        },
        /// A touchpad gesture.
        Gesture(Gesture),
        /// A touchscreen contact `slot` went down, moved, or lifted. `x` and
        /// `y` are fractions (0 to 1) of the screen it covers.
        TouchDown {
            slot: i32,
            x: f64,
            y: f64,
        },
        TouchMotion {
            slot: i32,
            x: f64,
            y: f64,
        },
        TouchUp {
            slot: i32,
        },
        /// Every contact was cancelled (a palm, or the device went away).
        TouchCancel,
        /// The touch events since the last frame belong together.
        TouchFrame,
        /// A drawing tablet or one of its tools.
        Tablet(TabletEvent),
        /// Laptop lid switch changed (`true` = closed, `false` = opened).
        LidClosed(bool),
        /// 2-in-1 tablet-mode switch changed (`true` = tablet mode).
        TabletMode(bool),
    }

    /// A drawing tablet (`device` numbers it for the session) or a tool
    /// on one. Positions are fractions (0 to 1) of the screen it covers.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum TabletEvent {
        Added {
            device: u32,
            vendor: u32,
            product: u32,
        },
        Removed {
            device: u32,
        },
        /// A tool came into range of the tablet, or left it.
        Proximity {
            device: u32,
            tool: TabletTool,
            entered: bool,
            axes: TabletAxes,
        },
        Axis {
            device: u32,
            tool: TabletTool,
            axes: TabletAxes,
        },
        /// The tip touched the surface, or lifted.
        Tip {
            device: u32,
            tool: TabletTool,
            down: bool,
            axes: TabletAxes,
        },
        /// A button on the tool (`BTN_STYLUS`, `BTN_STYLUS2`, ...).
        Button {
            device: u32,
            tool: TabletTool,
            button: u32,
            pressed: bool,
        },
    }

    /// One physical tool: a pen, its eraser end, an airbrush, a puck.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct TabletTool {
        /// Unique in the session, whether or not the tool reports a serial.
        pub id: u64,
        pub kind: TabletToolKind,
        /// The tool's serial number, or 0.
        pub serial: u64,
        /// The vendor's tool type id (Wacom's), or 0.
        pub hardware_id: u64,
        /// Which [`tablet_axis`] values the tool reports.
        pub axes: u8,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TabletToolKind {
        Pen,
        Eraser,
        Brush,
        Pencil,
        Airbrush,
        Mouse,
        Lens,
    }

    /// Optional tablet axes, as bits of [`TabletTool::axes`] and
    /// [`TabletAxes::changed`].
    pub mod tablet_axis {
        pub const PRESSURE: u8 = 1 << 0;
        pub const DISTANCE: u8 = 1 << 1;
        pub const TILT: u8 = 1 << 2;
        pub const ROTATION: u8 = 1 << 3;
        pub const SLIDER: u8 = 1 << 4;
        pub const WHEEL: u8 = 1 << 5;
    }

    /// A tool's state with an event. `changed` holds the [`tablet_axis`]
    /// bits that moved; the position is always current.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct TabletAxes {
        pub x: f64,
        pub y: f64,
        /// 0 to 1.
        pub pressure: f64,
        /// 0 to 1.
        pub distance: f64,
        /// Degrees from the vertical, (x, y).
        pub tilt: (f64, f64),
        /// Degrees clockwise.
        pub rotation: f64,
        /// -1 to 1.
        pub slider: f64,
        /// Degrees turned, and wheel clicks.
        pub wheel: (f64, i32),
        pub changed: u8,
    }

    /// A touchpad gesture, in pointer-motion units. `Update`s carry the
    /// change since the last one; `cancelled` ends lifted fingers early.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Gesture {
        SwipeBegin {
            fingers: u32,
        },
        SwipeUpdate {
            dx: f64,
            dy: f64,
        },
        SwipeEnd {
            cancelled: bool,
        },
        /// `scale` is relative to the start (1 = unchanged); `rotation` is
        /// in degrees clockwise since the last update.
        PinchBegin {
            fingers: u32,
        },
        PinchUpdate {
            dx: f64,
            dy: f64,
            scale: f64,
            rotation: f64,
        },
        PinchEnd {
            cancelled: bool,
        },
        HoldBegin {
            fingers: u32,
        },
        HoldEnd {
            cancelled: bool,
        },
    }

    /// Keyboard indicator LEDs (Caps Lock, Num Lock, Scroll Lock).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct KeyboardLeds {
        pub num_lock: bool,
        pub caps_lock: bool,
        pub scroll_lock: bool,
    }

    pub const EV_SYN: u16 = 0x00;
    pub const EV_KEY: u16 = 0x01;
    pub const EV_REL: u16 = 0x02;
    pub const EV_ABS: u16 = 0x03;
    pub const EV_LED: u16 = 0x11;
    pub const SYN_REPORT: u16 = 0;
    pub const SYN_DROPPED: u16 = 3;
    pub const LED_NUML: u16 = 0x00;
    pub const LED_CAPSL: u16 = 0x01;
    pub const LED_SCROLLL: u16 = 0x02;
    pub const REL_X: u16 = 0x00;
    pub const REL_Y: u16 = 0x01;
    pub const REL_HWHEEL: u16 = 0x06;
    pub const REL_WHEEL: u16 = 0x08;
    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_MT_SLOT: u16 = 0x2f;
    pub const ABS_MT_POSITION_X: u16 = 0x35;
    pub const ABS_MT_POSITION_Y: u16 = 0x36;
    pub const ABS_MT_TRACKING_ID: u16 = 0x39;
    pub const BTN_LEFT: u16 = 0x110;
    pub const BTN_RIGHT: u16 = 0x111;
    pub const BTN_MIDDLE: u16 = 0x112;
    pub const BTN_TOOL_FINGER: u16 = 0x145;
    pub const BTN_TOUCH: u16 = 0x14a;
    pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
    pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
    pub const BTN_TOOL_QUADTAP: u16 = 0x14f;
    pub const KEY_A: u16 = 30;
    pub const KEY_MUTE: u16 = 113;
    pub const KEY_VOLUMEDOWN: u16 = 114;
    pub const KEY_VOLUMEUP: u16 = 115;
    pub const KEY_BRIGHTNESSDOWN: u16 = 224;
    pub const KEY_BRIGHTNESSUP: u16 = 225;
    pub const KEY_MICMUTE: u16 = 248;
    pub const KEY_NEXTSONG: u16 = 163;
    pub const KEY_PLAYPAUSE: u16 = 164;
    pub const KEY_PREVIOUSSONG: u16 = 165;
    pub const KEY_PLAYCD: u16 = 200;
    pub const KEY_PAUSECD: u16 = 201;
    /// Volume, microphone, backlight, and playback keys. The compositor
    /// hands them to the shell instead of the focused window; the shell
    /// sends playback keys to the current MPRIS player.
    pub const MEDIA_KEYS: [u16; 11] = [
        KEY_MUTE,
        KEY_VOLUMEDOWN,
        KEY_VOLUMEUP,
        KEY_BRIGHTNESSDOWN,
        KEY_BRIGHTNESSUP,
        KEY_MICMUTE,
        KEY_NEXTSONG,
        KEY_PLAYPAUSE,
        KEY_PREVIOUSSONG,
        KEY_PLAYCD,
        KEY_PAUSECD,
    ];
    /// The media keys that step a level and so repeat while held. The mute
    /// keys toggle: repeating them would flip the mute on every repeat and
    /// leave it in whichever state the release happened to land on.
    pub const REPEATING_MEDIA_KEYS: [u16; 4] = [
        KEY_VOLUMEDOWN,
        KEY_VOLUMEUP,
        KEY_BRIGHTNESSDOWN,
        KEY_BRIGHTNESSUP,
    ];
    pub const INPUT_PROP_POINTER: u16 = 0x00;
    pub const INPUT_PROP_DIRECT: u16 = 0x01;
    pub const INPUT_PROP_BUTTONPAD: u16 = 0x02;

    /// One `input_event` without its timestamp.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RawInputEvent {
        pub kind: u16,
        pub code: u16,
        pub value: i32,
    }

    /// `input_absinfo` range of an absolute axis.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct AbsRange {
        pub minimum: i32,
        pub maximum: i32,
        /// Units per millimetre; zero when the device does not report it.
        pub resolution: i32,
    }
}

/// Virtual-terminal session control for the direct backend.
pub mod vt {
    pub use crate::platform::vt::{ActiveVtWatch, Console};
}

/// Pseudoterminal-backed child sessions.
pub mod pty {
    pub use crate::platform::pty::{Pty, PtyChild};
}

/// Directory change notification.
pub mod watch {
    pub use crate::platform::watch::DirectoryWatcher;
}

/// Kernel device events: power supply, backlight, and hot-plug changes
/// arrive as readiness on one descriptor instead of being polled.
pub mod route {
    pub use crate::platform::route::{Monitor, hostname, links};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Link {
        pub name: String,
        pub up: bool,
        pub ethernet: bool,
        pub addresses: Vec<std::net::IpAddr>,
    }
}

/// User accounts and groups, resolved through the system's user database
/// (NSS on Linux: `/etc/passwd`, systemd-homed, LDAP, SSSD), and which of
/// them are people rather than system accounts.
pub mod users {
    use std::io;
    use std::path::PathBuf;

    /// A user record, with every group the user is in (the primary one
    /// included).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct User {
        pub name: String,
        pub uid: u32,
        pub gid: u32,
        pub gecos: String,
        pub home: PathBuf,
        /// `/bin/sh` when the record names none.
        pub shell: PathBuf,
        pub groups: Vec<u32>,
    }

    impl User {
        /// The full name: the first comma-separated GECOS field, trimmed.
        /// Empty when the record has none.
        pub fn full_name(&self) -> &str {
            self.gecos.split(',').next().unwrap_or_default().trim()
        }

        /// The name people see: the full name, else the login name.
        pub fn display_name(&self) -> &str {
            match self.full_name() {
                "" => &self.name,
                full => full,
            }
        }

        /// Whether the shell lets the account log in (not `nologin` or
        /// `false`).
        pub fn has_login_shell(&self) -> bool {
            !(self.shell.ends_with("nologin") || self.shell.ends_with("false"))
        }
    }

    /// A group record. `members` lists only those named in the group
    /// itself; a user whose primary group it is is not repeated there (see
    /// [`User::groups`]).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Group {
        pub name: String,
        pub gid: u32,
        pub members: Vec<String>,
    }

    /// Looks up `name`, with its groups. `NotFound` when there is no such
    /// user.
    pub fn by_name(name: &str) -> io::Result<User> {
        crate::platform::users::by_name(name)
    }

    /// Looks up the account with `uid`, with its groups. `NotFound` when
    /// there is none.
    pub fn by_uid(uid: u32) -> io::Result<User> {
        crate::platform::users::by_uid(uid)
    }

    /// The account this process runs as (its real user ID). Never `$USER`:
    /// the environment is not the user database.
    pub fn current() -> io::Result<User> {
        by_uid(crate::process::user_id())
    }

    /// The login name of [`current`].
    pub fn current_name() -> io::Result<String> {
        current().map(|user| user.name)
    }

    /// Looks up the group `name`. `NotFound` when there is none.
    pub fn group(name: &str) -> io::Result<Group> {
        crate::platform::users::group(name)
    }

    /// The groups whose members may administer the computer, in the order
    /// distributions use them.
    pub const ADMIN_GROUPS: [&str; 3] = ["wheel", "sudo", "admin"];

    /// The [`ADMIN_GROUPS`] this system has, in that order. The first is
    /// the one new administrators join.
    pub fn admin_groups() -> Vec<Group> {
        ADMIN_GROUPS
            .into_iter()
            .filter_map(|name| group(name).ok())
            .collect()
    }

    /// People's accounts: every account the user database lists whose UID
    /// is in [`people_uids`] and whose shell allows logging in, each once,
    /// at most `limit` of them, in the database's order.
    ///
    /// Listing needs the database to enumerate. Local and systemd-homed
    /// accounts always do; LDAP and SSSD often have enumeration turned off,
    /// and their accounts then resolve by name ([`by_name`]) but are not
    /// listed.
    pub fn people(limit: usize) -> Vec<User> {
        let range = people_uids();
        crate::platform::users::list(
            &mut |user| range.contains(user.uid) && user.has_login_shell(),
            limit,
        )
    }

    /// Where `useradd` reads the UID range of people's accounts.
    pub const LOGIN_DEFS: &str = "/etc/login.defs";

    /// The UIDs of people's accounts, as opposed to root and system
    /// (service) accounts.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct UidRange {
        pub min: u32,
        pub max: u32,
    }

    impl UidRange {
        /// `UID_MIN` and `UID_MAX` when `login.defs` sets neither.
        pub const DEFAULT: Self = Self {
            min: 1000,
            max: 60000,
        };

        pub fn contains(self, uid: u32) -> bool {
            (self.min..=self.max).contains(&uid)
        }

        /// The range `UID_MIN` and `UID_MAX` in `login.defs` text give.
        ///
        /// A key set more than once gives the narrowest range: the largest
        /// `UID_MIN` and the smallest `UID_MAX`. `useradd` itself takes the
        /// last of each, but this range is the root helper's check that an
        /// account is a person's, so a file that contradicts itself must
        /// never widen it. Root (UID 0) is never in the range, whatever
        /// the file says. Text after `#` is a comment; values that are not
        /// numbers are ignored.
        pub fn parse(login_defs: &str) -> Self {
            let mut min: Option<u32> = None;
            let mut max: Option<u32> = None;
            for line in login_defs.lines() {
                let line = line.split('#').next().unwrap_or_default();
                let mut words = line.split_whitespace();
                let (Some(key), Some(value)) = (words.next(), words.next()) else {
                    continue;
                };
                let Ok(value) = value.parse::<u32>() else {
                    continue;
                };
                match key {
                    "UID_MIN" => min = Some(min.map_or(value, |old| old.max(value))),
                    "UID_MAX" => max = Some(max.map_or(value, |old| old.min(value))),
                    _ => {}
                }
            }
            Self {
                min: min.unwrap_or(Self::DEFAULT.min).max(1),
                max: max.unwrap_or(Self::DEFAULT.max),
            }
        }
    }

    /// The people range from [`LOGIN_DEFS`] (see [`UidRange::parse`]); the
    /// defaults when the file is missing.
    pub fn people_uids() -> UidRange {
        UidRange::parse(&std::fs::read_to_string(LOGIN_DEFS).unwrap_or_default())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn repeated_login_defs_keys_narrow_the_range() {
            assert_eq!(UidRange::parse(""), UidRange::DEFAULT);
            assert_eq!(
                UidRange::parse("UID_MIN 500\n# UID_MIN 5\nUID_MAX\t2000 # x\n"),
                UidRange {
                    min: 500,
                    max: 2000
                }
            );
            assert_eq!(
                UidRange::parse("UID_MIN 1000\nUID_MAX 60000\nUID_MIN 500\nUID_MAX 70000\n"),
                UidRange {
                    min: 1000,
                    max: 60000
                }
            );
            assert_eq!(
                UidRange::parse("UID_MIN 0\nUID_MAX x\n"),
                UidRange { min: 1, max: 60000 }
            );
            assert!(!UidRange::parse("UID_MIN 0\n").contains(0));
        }

        #[test]
        fn names_come_from_gecos() {
            let mut user = User {
                name: "ada".into(),
                uid: 1000,
                gid: 1000,
                gecos: " Ada Lovelace ,room 1,,".into(),
                home: "/home/ada".into(),
                shell: "/bin/zsh".into(),
                groups: vec![1000],
            };
            assert_eq!(user.full_name(), "Ada Lovelace");
            assert_eq!(user.display_name(), "Ada Lovelace");
            assert!(user.has_login_shell());
            user.gecos.clear();
            user.shell = "/usr/sbin/nologin".into();
            assert_eq!(user.display_name(), "ada");
            assert!(!user.has_login_shell());
            user.shell = "/bin/false".into();
            assert!(!user.has_login_shell());
        }
    }
}

/// Login sessions, for the greeter: PAM transactions, starting a session
/// process on a VT with a user's credentials, and virtual terminal
/// allocation. Only a root process can use most of it.
pub mod session {
    pub use crate::platform::session::{Pam, activate_vt, active_vt, free_vt, release_tty, spawn};
    pub use crate::users::User;

    /// Something PAM says or asks during a conversation. Prompts are
    /// answered with `Some(text)`; `None` cancels.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Message<'a> {
        /// A prompt whose answer is hidden (a password).
        Secret(&'a str),
        /// A prompt whose answer is shown (a user name, an OTP code).
        Visible(&'a str),
        Info(&'a str),
        Error(&'a str),
    }
}

pub mod power {
    pub use crate::platform::power::{
        backlight, battery, brightness, charge_limit, perform, platform_profile, set_brightness,
        set_charge_limit, set_platform_profile,
    };

    /// Machine-wide power transition requested from the shell.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SystemAction {
        Suspend,
        Reboot,
        PowerOff,
    }

    /// Firmware/ACPI platform power profile (`low-power`, `balanced`, `performance`).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct PlatformProfile {
        pub active: String,
        /// Whether this process may switch it directly.
        pub writable: bool,
        /// The modes it offers (`low-power`, `balanced`, `performance`…).
        pub choices: Vec<String>,
    }

    /// A battery charge limit (`charge_types` Long_Life or an 80% end
    /// threshold), which keeps a laptop that is usually plugged in healthy.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ChargeLimit {
        pub enabled: bool,
        /// Whether this process may change it.
        pub writable: bool,
    }

    /// The panel backlight: the same device brightness reads, the sysfs
    /// write sets, and logind's `SetBrightness` is asked for (`firmware`
    /// before `platform` before `raw`, then by name).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Backlight {
        /// The device name (`intel_backlight`), as session managers name it.
        pub name: String,
        pub current: u32,
        pub max: u32,
        /// Whether this process may write the level directly.
        pub writable: bool,
    }

    impl Backlight {
        /// The raw level for `percent`, never fully off.
        pub fn level(&self, percent: u8) -> u32 {
            ((u64::from(self.max) * u64::from(percent.clamp(1, 100)) / 100) as u32).max(1)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Battery {
        pub percent: u8,
        pub charging: bool,
        /// Estimated minutes until empty while discharging.
        pub minutes_left: Option<u32>,
        /// Full charge as a percentage of the design capacity, when reported.
        pub health_percent: Option<u8>,
        /// Charge cycle count, when reported and positive.
        pub cycle_count: Option<u32>,
    }
}

/// Radio kill switches (`/dev/rfkill`): airplane mode and the Wi-Fi and
/// Bluetooth soft blocks. The descriptor is readable when a switch
/// changes, so state follows without polling.
pub mod rfkill {
    pub use crate::platform::rfkill::Rfkill;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RadioKind {
        Wlan,
        Bluetooth,
        Other(u8),
    }

    impl RadioKind {
        pub fn code(self) -> u8 {
            match self {
                Self::Wlan => 1,
                Self::Bluetooth => 2,
                Self::Other(code) => code,
            }
        }

        pub fn from_code(code: u8) -> Self {
            match code {
                1 => Self::Wlan,
                2 => Self::Bluetooth,
                code => Self::Other(code),
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Radio {
        pub index: u32,
        pub kind: RadioKind,
        /// Blocked by software (airplane mode, a settings switch).
        pub soft_blocked: bool,
        /// Blocked by a hardware switch the user must flip.
        pub hard_blocked: bool,
    }

    /// Operations of `struct rfkill_event`.
    pub const OP_ADD: u8 = 0;
    pub const OP_DEL: u8 = 1;
    pub const OP_CHANGE: u8 = 2;
    pub const OP_CHANGE_ALL: u8 = 3;

    /// Applies one 8-byte `rfkill_event` to `radios`; returns whether it
    /// changed anything.
    pub fn apply_event(radios: &mut Vec<Radio>, event: &[u8; 8]) -> bool {
        let radio = Radio {
            index: u32::from_ne_bytes([event[0], event[1], event[2], event[3]]),
            kind: RadioKind::from_code(event[4]),
            soft_blocked: event[6] != 0,
            hard_blocked: event[7] != 0,
        };
        let position = radios.iter().position(|known| known.index == radio.index);
        match (event[5], position) {
            (OP_DEL, Some(position)) => {
                radios.remove(position);
                true
            }
            (OP_ADD | OP_CHANGE, Some(position)) => {
                let changed = radios[position] != radio;
                radios[position] = radio;
                changed
            }
            (OP_ADD | OP_CHANGE, None) if radios.len() < 64 => {
                radios.push(radio);
                true
            }
            _ => false,
        }
    }

    /// The 8-byte request that blocks or unblocks `kind`, or every radio.
    pub fn block_request(kind: Option<RadioKind>, blocked: bool) -> [u8; 8] {
        [
            0,
            0,
            0,
            0,
            kind.map_or(0, RadioKind::code),
            OP_CHANGE_ALL,
            u8::from(blocked),
            0,
        ]
    }
}

/// Crashed processes of the calling user, from the system's core dump store.
/// The watcher's descriptor is readable when the store changes, so a crash
/// is seen without polling.
pub mod crash {
    pub use crate::platform::crash::CrashWatcher;

    /// One crashed process of the calling user in the current boot.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Crash {
        /// Process name (`comm`: at most 15 bytes on Linux).
        pub command: String,
        pub pid: u32,
        /// When it crashed, in microseconds since the Unix epoch.
        pub time_us: u64,
    }
}

/// Whole-system and per-process CPU, memory, disk, and network telemetry, for
/// the taskbar's usage applet and Quartz (Task Manager). Every read is a
/// one-shot sample; callers decide how often.
pub mod system {
    pub use crate::platform::system::{
        cpu_freq_scale, cpu_times, detailed_memory, detailed_processes, disk_stats, gpu_stats,
        memory, net_stats, per_cpu_freq_scales, per_cpu_times, power_stats, processes,
        system_summary,
    };

    /// GPU memory of the current user's processes in KiB (see
    /// [`ProcessInfo::gpu_kib`]); on integrated GPUs this is system RAM
    /// that programs' own memory figures leave out.
    pub use crate::platform::system::gpu_memory_kib;

    /// Memory of a control group (a systemd service or scope) that the
    /// system cannot give to other programs, and the processes in it and
    /// its child groups.
    pub use crate::platform::system::cgroup_usage;

    /// See [`cgroup_usage`].
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct CgroupUsage {
        /// Anonymous and shared memory plus unreclaimable kernel memory;
        /// page cache and reclaimable kernel caches, which the system frees
        /// for any program that needs them, are left out.
        pub private_kib: u64,
        pub pids: Vec<u32>,
    }

    /// CPU time spent since boot, summed over every CPU, in clock ticks.
    /// Usage over an interval is `Δbusy / Δtotal`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct CpuTimes {
        pub busy: u64,
        pub total: u64,
    }

    impl CpuTimes {
        /// Fractional CPU usage (0.0–100.0) between `earlier` and `self`.
        pub fn percent_f32_since(self, earlier: Self) -> Option<f32> {
            let total = self.total.checked_sub(earlier.total)?;
            let busy = self.busy.checked_sub(earlier.busy)?;
            (total > 0).then(|| (busy.min(total) as f64 * 100.0 / total as f64) as f32)
        }

        /// Frequency-scaled CPU utilization (0.0–100.0) between `earlier` and
        /// `self`, scaling raw busy percentage by `freq_scale` (`cur_freq / max_freq`,
        /// clamped to `0.0..=1.0`).
        pub fn scaled_percent_f32_since(self, earlier: Self, freq_scale: f32) -> Option<f32> {
            let scale = if freq_scale.is_finite() {
                freq_scale.clamp(0.0, 1.0)
            } else {
                1.0
            };
            self.percent_f32_since(earlier)
                .map(|pct| (pct * scale).clamp(0.0, 100.0))
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Memory {
        pub total_kib: u64,
        /// Memory that could be given to new programs without swapping.
        pub available_kib: u64,
    }

    impl Memory {
        pub fn used_kib(self) -> u64 {
            self.total_kib.saturating_sub(self.available_kib)
        }
    }

    /// Detailed memory breakdown for Quartz's Performance › Memory view.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct DetailedMemory {
        pub total_kib: u64,
        pub available_kib: u64,
        pub used_kib: u64,
        pub cached_kib: u64,
        pub buffers_kib: u64,
        pub swap_total_kib: u64,
        pub swap_used_kib: u64,
        pub committed_kib: u64,
        pub commit_limit_kib: u64,
    }

    /// One of the current user's processes.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ProcessUsage {
        pub pid: u32,
        /// The kernel's short name (at most 15 bytes).
        pub name: String,
        /// User plus system CPU time since the process started, in ticks.
        pub cpu_ticks: u64,
        /// Private memory (see [`parse_private_kib`]).
        pub memory_kib: u64,
    }

    /// Execution state of a process.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum ProcessState {
        Running,
        #[default]
        Sleeping,
        DiskSleep,
        Stopped,
        Zombie,
        Other,
    }

    impl ProcessState {
        pub const fn label(self) -> &'static str {
            match self {
                Self::Running => "Running",
                Self::Sleeping => "Sleeping",
                Self::DiskSleep => "Disk I/O",
                Self::Stopped => "Suspended",
                Self::Zombie => "Zombie",
                Self::Other => "Other",
            }
        }

        pub fn from_proc_char(c: char) -> Self {
            match c {
                'R' => Self::Running,
                'S' | 'I' => Self::Sleeping,
                'D' => Self::DiskSleep,
                'T' | 't' => Self::Stopped,
                'Z' => Self::Zombie,
                _ => Self::Other,
            }
        }
    }

    /// Detailed per-process record for Quartz (Task Manager).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ProcessInfo {
        pub pid: u32,
        pub ppid: u32,
        pub uid: u32,
        pub name: String,
        pub cmdline: String,
        pub state: ProcessState,
        pub cpu_ticks: u64,
        /// Private memory (see [`parse_private_kib`]).
        pub memory_kib: u64,
        pub threads: u32,
        pub read_bytes: u64,
        pub write_bytes: u64,
        /// The process's control group (`/system.slice/foo.service`), or
        /// empty when unknown.
        pub cgroup: String,
        /// The background FUSE daemon that mounts a running AppImage, not
        /// the app itself.
        pub appimage_mount: bool,
        /// GPU buffers its GPU connections hold, in KiB, kept apart from
        /// `memory_kib`: buffers shared with another connection (a window
        /// the compositor shows) count half (see [`drm_client_gpu_kib`]).
        /// Only known for the current user's processes, otherwise 0.
        pub gpu_kib: u64,
        /// See [`ProcessStat::start_ticks`]; pass it to
        /// [`crate::process::signal_process_started`].
        pub start_ticks: u64,
    }

    /// Cumulative block-device counters from `/proc/diskstats`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct DiskStat {
        pub name: String,
        pub read_bytes: u64,
        pub write_bytes: u64,
        pub io_ms: u64,
    }

    /// Cumulative network-interface byte counters from `/proc/net/dev`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct NetStat {
        pub name: String,
        pub rx_bytes: u64,
        pub tx_bytes: u64,
    }

    /// Snapshot of one DRM GPU device from `/sys/class/drm/card*`.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct GpuStat {
        /// DRM card name (e.g. `card1`).
        pub card: String,
        /// Human-readable GPU name (from `pci.ids` or vendor/device fallback).
        pub name: String,
        /// Kernel driver name (e.g. `i915`, `amdgpu`, `xe`, `nvidia`).
        pub driver: String,
        /// PCI bus slot (e.g. `0000:00:02.0`).
        pub pci_slot: String,
        /// Direct busy percentage (`0..=100`) when reported by the driver (e.g. `amdgpu`).
        pub busy_percent: Option<u8>,
        /// Cumulative idle residency in milliseconds (e.g. Intel `rc6_residency_ms`),
        /// used to compute `100% - Δidle / Δwall`.
        pub idle_residency_ms: Option<u64>,
        /// Current GPU engine frequency in MHz, if available.
        pub freq_mhz: Option<u32>,
        /// Maximum GPU engine frequency in MHz, if available.
        pub max_freq_mhz: Option<u32>,
        /// Dedicated VRAM used in bytes, if reported.
        pub vram_used_bytes: Option<u64>,
        /// Dedicated VRAM total in bytes, if reported.
        pub vram_total_bytes: Option<u64>,
        /// Temperature in degrees Celsius, if reported by hwmon.
        pub temp_c: Option<i32>,
    }

    /// Snapshot of system power draw, battery energy, and optional CPU RAPL counter.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct PowerStat {
        /// Instantaneous battery/system power rate in milliwatts (always non-negative).
        pub power_mw: Option<u32>,
        /// Battery state of charge (`0..=100`), if a battery is present.
        pub battery_percent: Option<u8>,
        /// Status string (`Discharging`, `Charging`, `Full`, `Not charging`, `AC`).
        pub status: String,
        /// Current stored battery energy in milliwatt-hours.
        pub energy_now_mwh: Option<u32>,
        /// Full-charge battery capacity in milliwatt-hours.
        pub energy_full_mwh: Option<u32>,
        /// Original design capacity in milliwatt-hours.
        pub energy_design_mwh: Option<u32>,
        /// Battery voltage in millivolts.
        pub voltage_mv: Option<u32>,
        /// Whether mains/AC power is online.
        pub ac_online: bool,
        /// Cumulative Intel/AMD RAPL package energy in microjoules, if readable.
        pub rapl_package_uj: Option<u64>,
    }

    /// A PCI vendor and device ID pair, as lowercase hex without `0x`.
    #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
    pub struct PciId {
        /// Vendor ID (`8086` for Intel).
        pub vendor: String,
        /// Device ID within the vendor's range.
        pub device: String,
    }

    /// The fields of a DRM card's `device/uevent` that name the hardware.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct DrmUevent {
        /// Kernel driver bound to the device (`i915`, `amdgpu`); empty if absent.
        pub driver: String,
        /// PCI IDs, absent for non-PCI devices.
        pub pci_id: Option<PciId>,
        /// PCI slot (`0000:00:02.0`); empty if absent.
        pub pci_slot: String,
    }

    /// Parses `/sys/class/drm/cardN/device/uevent`.
    pub fn parse_drm_uevent(uevent: &str) -> DrmUevent {
        let mut parsed = DrmUevent::default();
        for line in uevent.lines() {
            if let Some(v) = line.strip_prefix("DRIVER=") {
                v.trim().clone_into(&mut parsed.driver);
            } else if let Some(v) = line.strip_prefix("PCI_ID=")
                && let Some((vendor, device)) = v.trim().split_once(':')
            {
                parsed.pci_id = Some(PciId {
                    vendor: vendor.to_ascii_lowercase(),
                    device: device.to_ascii_lowercase(),
                });
            } else if let Some(v) = line.strip_prefix("PCI_SLOT_NAME=") {
                v.trim().clone_into(&mut parsed.pci_slot);
            }
        }
        parsed
    }

    /// Looks up a human-readable PCI vendor + device name in `pci.ids` text.
    pub fn lookup_pci_name(pci_ids: &str, vendor: &str, device: &str) -> Option<String> {
        // The list is over a megabyte: look for the lines, not at each one.
        // Its identifiers are in lower case.
        let find = |text: &str, key: &str| text.find(key).map(|at| at + key.len());
        let vendor = format!("\n{}  ", vendor.to_ascii_lowercase());
        let start = if pci_ids.starts_with(&vendor[1..]) {
            vendor.len() - 1
        } else {
            find(pci_ids, &vendor)?
        };
        let rest = &pci_ids[start..];
        let (vendor_name, devices) = rest.split_once('\n').unwrap_or((rest, ""));
        let vendor_name = vendor_name.trim();
        let end = devices
            .match_indices('\n')
            .map(|(at, _)| at + 1)
            .find(|&at| !devices[at..].starts_with(['\t', '#', '\n']))
            .unwrap_or(devices.len());
        let device = format!("\t{}  ", device.to_ascii_lowercase());
        let Some(dev_name) = devices[..end]
            .lines()
            .find_map(|line| line.strip_prefix(&device))
            .map(str::trim)
        else {
            return Some(vendor_name.to_owned());
        };
        let lower = dev_name.to_lowercase();
        let known = ["intel", "amd", "nvidia"];
        Some(if known.iter().any(|maker| lower.contains(maker)) {
            dev_name.to_owned()
        } else if vendor_name.contains("Intel") {
            format!("Intel {dev_name}")
        } else if vendor_name.contains("Advanced Micro Devices") {
            format!("AMD {dev_name}")
        } else if vendor_name.contains("NVIDIA") {
            format!("NVIDIA {dev_name}")
        } else if vendor_name.is_empty() {
            dev_name.to_owned()
        } else {
            format!("{vendor_name} {dev_name}")
        })
    }

    /// Host CPU, kernel, uptime, and scheduling summary.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct SystemSummary {
        pub cpu_model: String,
        pub cpu_cores: u32,
        pub cpu_freq_mhz: Option<u32>,
        /// Highest clock any core can reach (turbo included), if reported.
        pub cpu_max_freq_mhz: Option<u32>,
        pub uptime_secs: u64,
        pub load_avg: [f32; 3],
        pub context_switches: u64,
        pub processes_created: u64,
        pub kernel_version: String,
    }

    /// Parses one `cpu...` line of `/proc/stat`.
    fn parse_cpu_line(line: &str) -> Option<CpuTimes> {
        let values: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .take(8)
            .map(|value| value.parse().ok())
            .collect::<Option<_>>()?;
        let total: u64 = values.iter().sum();
        // idle and iowait are the 4th and 5th fields.
        let idle = values.get(3)? + values.get(4).copied().unwrap_or(0);
        Some(CpuTimes {
            busy: total.saturating_sub(idle),
            total,
        })
    }

    /// Parses the aggregate `cpu` line of a `/proc/stat`-style text.
    pub fn parse_cpu_times(stat: &str) -> Option<CpuTimes> {
        let line = stat.lines().find(|line| line.starts_with("cpu "))?;
        parse_cpu_line(line)
    }

    /// Parses every per-core `cpu0`, `cpu1`, ... line of `/proc/stat`.
    pub fn parse_per_cpu_times(stat: &str) -> Vec<CpuTimes> {
        stat.lines()
            .filter(|line| {
                line.strip_prefix("cpu")
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(|ch| ch.is_ascii_digit())
            })
            .filter_map(parse_cpu_line)
            .collect()
    }

    /// Boot-time counters from `/proc/stat`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct StatCounters {
        /// Context switches since boot (`ctxt`).
        pub context_switches: u64,
        /// Processes and threads created since boot (`processes`).
        pub processes_created: u64,
    }

    /// Parses the `ctxt` and `processes` counters from `/proc/stat`; a
    /// missing or malformed counter reads as zero.
    pub fn parse_stat_counters(stat: &str) -> StatCounters {
        let mut counters = StatCounters::default();
        for line in stat.lines() {
            if let Some(rest) = line.strip_prefix("ctxt ") {
                counters.context_switches = rest.trim().parse().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("processes ") {
                counters.processes_created = rest.trim().parse().unwrap_or(0);
            }
        }
        counters
    }

    /// Parses `MemTotal` and `MemAvailable` from a `/proc/meminfo`-style text,
    /// matching `free`'s `used` (`MemTotal - MemAvailable`). Falls back to
    /// `parse_detailed_memory` when `MemAvailable` is absent.
    pub fn parse_memory(meminfo: &str) -> Option<Memory> {
        let field = |key: &str| {
            meminfo
                .lines()
                .find_map(|line| line.strip_prefix(key))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        };
        let total_kib = field("MemTotal:")?;
        let available_kib = match field("MemAvailable:") {
            Some(available) => available.min(total_kib),
            None => {
                let detailed = parse_detailed_memory(meminfo)?;
                detailed.total_kib.saturating_sub(detailed.used_kib)
            }
        };
        Some(Memory {
            total_kib,
            available_kib,
        })
    }

    /// A process's private memory in KiB: anonymous and shared-memory
    /// pages, which no other program can use while it holds them. Pages of
    /// files (its binary, libraries, fonts) are left out: the system drops
    /// and rereads them whenever any program needs the memory. With the
    /// process's `smaps_rollup` (only readable for one's own processes),
    /// pages shared with other processes are split among them (`Pss_*`);
    /// otherwise `status`'s resident counts are used, which count pages a
    /// forked process still shares with its parent in full.
    pub fn parse_private_kib(rollup: Option<&str>, status: &str) -> Option<u64> {
        let field = |text: &str, key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
        };
        if let Some(rollup) = rollup
            && let Some(anon) = field(rollup, "Pss_Anon:")
        {
            return Some(anon + field(rollup, "Pss_Shmem:").unwrap_or(0));
        }
        match field(status, "RssAnon:") {
            Some(anon) => Some(anon + field(status, "RssShmem:").unwrap_or(0)),
            None => field(status, "VmRSS:"),
        }
    }

    /// A control group's private memory in KiB from its `memory.stat`
    /// (bytes): anonymous, shared memory, socket buffers, and kernel memory
    /// except reclaimable slab caches. See [`CgroupUsage`].
    pub fn parse_cgroup_private_kib(stat: &str) -> Option<u64> {
        let field = |key: &str| {
            stat.lines().find_map(|line| {
                let (name, value) = line.split_once(' ')?;
                (name == key).then(|| value.trim().parse::<u64>().ok())?
            })
        };
        let anon = field("anon")?;
        let kernel = field("kernel")
            .unwrap_or(0)
            .saturating_sub(field("slab_reclaimable").unwrap_or(0));
        let bytes = anon + field("shmem").unwrap_or(0) + field("sock").unwrap_or(0) + kernel;
        Some(bytes / 1024)
    }

    /// One GPU connection's memory from its `/proc/<pid>/fdinfo/<fd>`
    /// (`drm-client-id`, `drm-resident-*`, `drm-shared-*`): its client id
    /// and its resident KiB with shared buffers counted half, as each is
    /// held by two connections. `None` for anything but a GPU connection.
    pub fn drm_client_gpu_kib(fdinfo: &str) -> Option<(u64, u64)> {
        let kib = |value: &str| {
            let mut words = value.split_whitespace();
            let number: u64 = words.next()?.parse().ok()?;
            Some(match words.next() {
                None => number / 1024,
                Some("KiB") => number,
                Some("MiB") => number << 10,
                Some("GiB") => number << 20,
                Some(_) => return None,
            })
        };
        let mut client = None;
        let (mut resident, mut shared) = (0u64, 0u64);
        for line in fdinfo.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if key == "drm-client-id" {
                client = value.trim().parse().ok();
            } else if key.starts_with("drm-resident-") {
                resident += kib(value).unwrap_or(0);
            } else if key.starts_with("drm-shared-") {
                shared += kib(value).unwrap_or(0);
            }
        }
        let shared = shared.min(resident);
        Some((client?, resident - shared + shared / 2))
    }

    /// The unified (cgroup v2) path in `/proc/<pid>/cgroup`.
    pub fn parse_cgroup_path(cgroup: &str) -> Option<&str> {
        cgroup.lines().find_map(|line| line.strip_prefix("0::"))
    }

    /// The deepest control group containing both `a` and `b` (cgroup v2
    /// paths such as `/user.slice/app.scope`), cut at a `/`.
    pub fn common_cgroup<'a>(a: &'a str, b: &str) -> &'a str {
        let mut end = 0;
        for ((index, x), y) in a.char_indices().zip(b.chars()) {
            if x != y {
                return &a[..end];
            }
            if x == '/' {
                end = index;
            }
        }
        let shorter = a.len().min(b.len());
        let at_boundary = |text: &str| text.len() == shorter || text[shorter..].starts_with('/');
        if at_boundary(a) && at_boundary(b) {
            &a[..shorter]
        } else {
            &a[..end]
        }
    }

    /// Parses full memory metrics from `/proc/meminfo`.
    pub fn parse_detailed_memory(meminfo: &str) -> Option<DetailedMemory> {
        let field = |key: &str| {
            meminfo
                .lines()
                .find_map(|line| line.strip_prefix(key))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        };
        let total_kib = field("MemTotal:")?;
        let buffers_kib = field("Buffers:").unwrap_or(0);
        let cached_raw = field("Cached:").unwrap_or(0);
        let reclaimable = field("SReclaimable:").unwrap_or(0);
        let shmem = field("Shmem:").unwrap_or(0);
        let cached_kib = cached_raw.saturating_add(reclaimable).saturating_sub(shmem);
        let used_kib = if let (Some(free), Some(_), Some(_)) =
            (field("MemFree:"), field("Buffers:"), field("Cached:"))
        {
            total_kib
                .saturating_sub(free)
                .saturating_sub(buffers_kib)
                .saturating_sub(cached_kib)
        } else {
            total_kib.saturating_sub(field("MemAvailable:")?)
        };
        let available_kib =
            field("MemAvailable:").unwrap_or_else(|| total_kib.saturating_sub(used_kib));
        let swap_total_kib = field("SwapTotal:").unwrap_or(0);
        let swap_free_kib = field("SwapFree:").unwrap_or(swap_total_kib);
        let swap_used_kib = swap_total_kib.saturating_sub(swap_free_kib);
        let committed_kib = field("Committed_AS:").unwrap_or(0);
        let commit_limit_kib = field("CommitLimit:").unwrap_or(total_kib + swap_total_kib);
        Some(DetailedMemory {
            total_kib,
            available_kib,
            used_kib,
            cached_kib,
            buffers_kib,
            swap_total_kib,
            swap_used_kib,
            committed_kib,
            commit_limit_kib,
        })
    }

    /// The fields of a `/proc/PID/stat` line Crystal reads.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ProcessStat {
        /// Command name (`comm`), at most 15 bytes.
        pub name: String,
        /// Scheduler state.
        pub state: ProcessState,
        /// Parent process ID; zero for the kernel's own threads.
        pub ppid: u32,
        /// User plus system CPU time in clock ticks.
        pub cpu_ticks: u64,
        /// Threads in the process, at least one.
        pub threads: u32,
        /// When the process started, in clock ticks since boot (field 22);
        /// with the pid it names one process, even after the pid is reused.
        /// Zero when the record has none.
        pub start_ticks: u64,
        /// Resident pages, as the kernel last added them up (field 24).
        pub resident_pages: u64,
    }

    /// Parses a `/proc/PID/stat` line. The name is in parentheses and may
    /// itself contain spaces or `)`.
    pub fn parse_process_stat(stat: &str) -> Option<ProcessStat> {
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        let name = stat.get(open + 1..close)?.to_owned();
        let mut fields = stat.get(close + 1..)?.split_whitespace();
        // Field 3: state; field 4: ppid; fields 14 & 15: utime & stime; field 20: num_threads.
        let state_ch = fields.next()?.chars().next().unwrap_or('?');
        let ppid: u32 = fields.next()?.parse().ok()?;
        let utime: u64 = fields.nth(9)?.parse().ok()?;
        let stime: u64 = fields.next()?.parse().ok()?;
        let threads: u32 = fields.nth(4).and_then(|s| s.parse().ok()).unwrap_or(1);
        let start_ticks: u64 = fields.nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let resident_pages: u64 = fields.nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        Some(ProcessStat {
            name,
            state: ProcessState::from_proc_char(state_ch),
            ppid,
            cpu_ticks: utime.saturating_add(stime),
            threads: threads.max(1),
            start_ticks,
            resident_pages,
        })
    }

    /// Parses physical block device counters from `/proc/diskstats`.
    pub fn parse_disk_stats(text: &str) -> Vec<DiskStat> {
        let mut out = Vec::new();
        for line in text.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 14 {
                continue;
            }
            let name = cols[2];
            if !is_physical_disk(name) {
                continue;
            }
            let read_sectors: u64 = cols[5].parse().unwrap_or(0);
            let write_sectors: u64 = cols[9].parse().unwrap_or(0);
            let io_ms: u64 = cols[12].parse().unwrap_or(0);
            out.push(DiskStat {
                name: name.to_owned(),
                read_bytes: read_sectors.saturating_mul(512),
                write_bytes: write_sectors.saturating_mul(512),
                io_ms,
            });
        }
        out
    }

    fn is_physical_disk(name: &str) -> bool {
        if let Some(rest) = name.strip_prefix("nvme") {
            return rest.contains('n') && !rest.contains('p');
        }
        if let Some(rest) = name.strip_prefix("mmcblk") {
            return !rest.contains('p');
        }
        if let Some(rest) = name
            .strip_prefix("sd")
            .or_else(|| name.strip_prefix("vd"))
            .or_else(|| name.strip_prefix("hd"))
        {
            return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase());
        }
        false
    }

    /// Parses non-loopback interface counters from `/proc/net/dev`.
    pub fn parse_net_stats(text: &str) -> Vec<NetStat> {
        let mut out = Vec::new();
        for line in text.lines().skip(2) {
            let Some((iface, rest)) = line.split_once(':') else {
                continue;
            };
            let name = iface.trim();
            if name.is_empty() || name == "lo" {
                continue;
            }
            let cols: Vec<&str> = rest.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            let rx_bytes: u64 = cols[0].parse().unwrap_or(0);
            let tx_bytes: u64 = cols[8].parse().unwrap_or(0);
            out.push(NetStat {
                name: name.to_owned(),
                rx_bytes,
                tx_bytes,
            });
        }
        out
    }

    /// Parses uptime in whole seconds from `/proc/uptime`.
    pub fn parse_uptime(text: &str) -> u64 {
        text.split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .map_or(0, |secs| secs.max(0.0) as u64)
    }

    /// Parses 1-, 5-, and 15-minute load averages from `/proc/loadavg`.
    pub fn parse_loadavg(text: &str) -> [f32; 3] {
        let mut it = text.split_whitespace();
        let next = |it: &mut std::str::SplitWhitespace<'_>| {
            it.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0)
        };
        [next(&mut it), next(&mut it), next(&mut it)]
    }

    /// The processor summary in `/proc/cpuinfo`.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct CpuInfo {
        /// The first `model name`; empty if absent.
        pub model: String,
        /// Logical cores, at least one.
        pub cores: u32,
        /// Mean `cpu MHz` across cores, if any reports it.
        pub mhz: Option<u32>,
    }

    /// Parses `/proc/cpuinfo`.
    pub fn parse_cpuinfo(text: &str) -> CpuInfo {
        let mut model = String::new();
        let mut cores = 0u32;
        let mut mhz_sum = 0.0f64;
        let mut mhz_count = 0u32;
        for line in text.lines() {
            let Some((key, val)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            if key == "processor" {
                cores = cores.saturating_add(1);
            } else if key == "model name" && model.is_empty() {
                val.clone_into(&mut model);
            } else if key == "cpu MHz"
                && let Ok(mhz) = val.parse::<f64>()
            {
                mhz_sum += mhz;
                mhz_count += 1;
            }
        }
        let mhz = (mhz_count > 0).then(|| (mhz_sum / f64::from(mhz_count)).round() as u32);
        CpuInfo {
            model,
            cores: cores.max(1),
            mhz,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn private_memory_leaves_out_file_pages() {
            let rollup = "Rss: 9000 kB\nPss: 4000 kB\nPss_Anon: 1200 kB\nPss_File: 2700 kB\nPss_Shmem: 100 kB\n";
            let status =
                "VmRSS:\t9000 kB\nRssAnon:\t2500 kB\nRssFile:\t6000 kB\nRssShmem:\t500 kB\n";
            assert_eq!(parse_private_kib(Some(rollup), status), Some(1300));
            assert_eq!(parse_private_kib(None, status), Some(3000));
            assert_eq!(
                parse_private_kib(Some("Rss: 1 kB\n"), "VmRSS:\t700 kB\n"),
                Some(700)
            );
            assert_eq!(parse_private_kib(None, "Name:\tkthreadd\n"), None);
        }

        #[test]
        fn gpu_connections_count_shared_buffers_half() {
            let fdinfo = "pos:\t0\ndrm-driver:\ti915\ndrm-client-id:\t1196\ndrm-total-system0:\t103148 KiB\ndrm-shared-system0:\t28608 KiB\ndrm-resident-system0:\t101100 KiB\ndrm-resident-stolen-system0:\t0\n";
            assert_eq!(
                drm_client_gpu_kib(fdinfo),
                Some((1196, 101_100 - 28_608 + 14_304))
            );
            assert_eq!(
                drm_client_gpu_kib("drm-client-id: 7\ndrm-resident-vram0: 2 MiB\n"),
                Some((7, 2048))
            );
            assert_eq!(drm_client_gpu_kib("pos:\t0\nflags:\t02\n"), None);
        }

        #[test]
        fn cgroup_private_memory_leaves_out_caches() {
            let stat = "anon 17833984\nfile 33665024\nkernel 11755520\nsock 0\nshmem 12349440\nslab_reclaimable 5000000\n";
            assert_eq!(
                parse_cgroup_private_kib(stat),
                Some((17_833_984 + 12_349_440 + 11_755_520 - 5_000_000) / 1024)
            );
            assert_eq!(parse_cgroup_private_kib("file 10\n"), None);
            assert_eq!(
                parse_cgroup_path("0::/system.slice/systemd-udevd.service\n"),
                Some("/system.slice/systemd-udevd.service")
            );
        }

        #[test]
        fn parses_proc_samples() {
            let stat = "cpu  100 5 50 800 40 3 2 0 0 0\ncpu0 1 2 3 4 5 6 7 8\ncpu1 10 0 10 80 0 0 0 0\nctxt 98765\nprocesses 1234\n";
            assert_eq!(
                parse_cpu_times(stat),
                Some(CpuTimes {
                    busy: 160,
                    total: 1000
                })
            );
            let cores = parse_per_cpu_times(stat);
            assert_eq!(cores.len(), 2);
            assert_eq!(
                cores[1],
                CpuTimes {
                    busy: 20,
                    total: 100
                }
            );
            assert_eq!(
                parse_stat_counters(stat),
                StatCounters {
                    context_switches: 98765,
                    processes_created: 1234,
                }
            );
            let later = CpuTimes {
                busy: 260,
                total: 1400,
            };
            assert_eq!(
                later.percent_f32_since(parse_cpu_times(stat).unwrap()),
                Some(25.0)
            );
            assert_eq!(
                later.scaled_percent_f32_since(parse_cpu_times(stat).unwrap(), 0.2),
                Some(5.0)
            );
            let meminfo =
                "MemTotal:       16000000 kB\nMemFree: 1 kB\nMemAvailable:   12000000 kB\n";
            let memory = parse_memory(meminfo).unwrap();
            assert_eq!(memory.used_kib(), 4_000_000);
            let full_meminfo = "\
MemTotal:       16000000 kB
MemFree:         2000000 kB
MemAvailable:   13000000 kB
Buffers:          100000 kB
Cached:         11500000 kB
Shmem:            400000 kB
SReclaimable:     300000 kB
SwapTotal:       4000000 kB
SwapFree:        3500000 kB
Committed_AS:    5000000 kB
CommitLimit:    12000000 kB
";
            let full_memory = parse_detailed_memory(full_meminfo).unwrap();
            // used = 16M - 2M - 0.1M - (11.5M + 0.3M - 0.4M) = 2.5M
            assert_eq!(full_memory.used_kib, 2_500_000);
            assert_eq!(full_memory.swap_used_kib, 500_000);
            assert_eq!(full_memory.committed_kib, 5_000_000);
            // parse_memory uses MemAvailable directly (16M - 13M = 3M), matching `free`.
            assert_eq!(parse_memory(full_meminfo).unwrap().used_kib(), 3_000_000);
            assert_eq!(
                parse_process_stat(
                    "42 (Web Content) R 1 42 42 0 -1 4194560 1 0 0 0 30 12 0 0 20 0 7 0 98765 1 77"
                ),
                Some(ProcessStat {
                    name: "Web Content".into(),
                    state: ProcessState::Running,
                    ppid: 1,
                    cpu_ticks: 42,
                    threads: 7,
                    start_ticks: 98765,
                    resident_pages: 77,
                })
            );
            let ids = "# IDs\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t46a6  Other\n\
                8086  Intel Corporation\n\t0001  One\n\t\t8086 46a6  Sub\n\
                # note\n\t46a6  Alder Lake [Iris Xe]\n\nC 03  Display controller\n\t00ff  No\n";
            for (vendor, device, name) in [
                ("8086", "46A6", Some("Intel Alder Lake [Iris Xe]")),
                ("1002", "46a6", Some("AMD Other")),
                ("8086", "00ff", Some("Intel Corporation")),
                ("10de", "46a6", None),
            ] {
                assert_eq!(lookup_pci_name(ids, vendor, device).as_deref(), name);
            }
            let disks = parse_disk_stats(
                " 259 0 nvme0n1 10 0 200 5 20 0 400 8 0 13 13\n 259 1 nvme0n1p1 1 0 2 0 0 0 0 0 0 0 0\n 7 0 loop0 0 0 0 0 0 0 0 0 0 0 0\n",
            );
            assert_eq!(disks.len(), 1);
            assert_eq!(disks[0].name, "nvme0n1");
            assert_eq!(disks[0].read_bytes, 200 * 512);
            assert_eq!(disks[0].write_bytes, 400 * 512);
            let nets = parse_net_stats(
                "Inter-|   Receive |  Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets\n    lo: 100 1 0 0 0 0 0 0 100 1\n  wlan0: 5000 10 0 0 0 0 0 0 2000 5\n",
            );
            assert_eq!(nets.len(), 1);
            assert_eq!(nets[0].name, "wlan0");
            assert_eq!(nets[0].rx_bytes, 5000);
            assert_eq!(nets[0].tx_bytes, 2000);
            assert_eq!(parse_uptime("3661.42 7000.00\n"), 3661);
            assert_eq!(
                parse_loadavg("0.50 1.25 2.00 1/400 1234\n"),
                [0.5, 1.25, 2.0]
            );
        }
    }
}

pub mod uevent {
    /// A nonblocking subscription to kernel uevents. Register it with
    /// [`crate::poll::wait`] and drain it with `read` until `None`. If the
    /// queue overflowed while unread, the lost events are skipped.
    pub use crate::platform::uevent::UeventSocket;

    /// One kernel uevent with the fields Crystal acts on.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Uevent {
        /// `add`, `remove`, `change`, …
        pub action: String,
        /// `power_supply`, `backlight`, …
        pub subsystem: String,
        /// Device path below `/sys`.
        pub devpath: String,
    }

    /// Parses one kernel uevent datagram (`action@devpath` followed by
    /// NUL-separated `KEY=VALUE` pairs). udev's re-broadcasts (`libudev`
    /// header) and malformed data return `None`.
    pub fn parse(datagram: &[u8]) -> Option<Uevent> {
        let mut fields = datagram.split(|byte| *byte == 0);
        let header = std::str::from_utf8(fields.next()?).ok()?;
        let (action, devpath) = header.split_once('@')?;
        let mut event = Uevent {
            action: action.to_owned(),
            subsystem: String::new(),
            devpath: devpath.to_owned(),
        };
        for field in fields {
            let Ok(field) = std::str::from_utf8(field) else {
                continue;
            };
            if let Some(subsystem) = field.strip_prefix("SUBSYSTEM=") {
                subsystem.clone_into(&mut event.subsystem);
            }
        }
        (!event.action.is_empty()).then_some(event)
    }

    /// Parses one `libudev`-framed netlink uevent datagram (group 2):
    /// 40-byte header (`"libudev\0"`, big-endian magic `0xfeedcafe`, host-endian
    /// `header_size`, `properties_off`, `properties_len`) followed by
    /// NUL-separated `KEY=VALUE` properties.
    pub fn parse_udev(datagram: &[u8]) -> Option<Uevent> {
        if datagram.len() < 40 || &datagram[..8] != b"libudev\0" {
            return None;
        }
        let magic = u32::from_be_bytes(datagram[8..12].try_into().ok()?);
        if magic != 0xfeed_cafe {
            return None;
        }
        let prop_off = u32::from_ne_bytes(datagram[16..20].try_into().ok()?) as usize;
        let prop_len = u32::from_ne_bytes(datagram[20..24].try_into().ok()?) as usize;
        let prop_end = prop_off.checked_add(prop_len)?;
        if prop_off < 40 || prop_end > datagram.len() {
            return None;
        }
        let mut event = Uevent::default();
        for field in datagram[prop_off..prop_end].split(|byte| *byte == 0) {
            let Ok(field) = std::str::from_utf8(field) else {
                continue;
            };
            if let Some(action) = field.strip_prefix("ACTION=") {
                action.clone_into(&mut event.action);
            } else if let Some(subsystem) = field.strip_prefix("SUBSYSTEM=") {
                subsystem.clone_into(&mut event.subsystem);
            } else if let Some(devpath) = field.strip_prefix("DEVPATH=") {
                devpath.clone_into(&mut event.devpath);
            }
        }
        (!event.action.is_empty()).then_some(event)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn parses_kernel_datagrams_and_rejects_udev_headers() {
            let event = super::parse(
                b"change@/devices/LNXSYSTM:00/PNP0C0A:00/power_supply/BAT0\0ACTION=change\0SUBSYSTEM=power_supply\0",
            )
            .unwrap();
            assert_eq!(event.action, "change");
            assert_eq!(event.subsystem, "power_supply");
            assert!(event.devpath.ends_with("BAT0"));
            assert!(super::parse(b"libudev\0\xfe\xed").is_none());
        }

        #[test]
        fn parses_udev_framed_datagrams() {
            let props = b"ACTION=add\0DEVPATH=/devices/pci0000:00/usb1\0SUBSYSTEM=usb\0";
            let mut pkt = Vec::with_capacity(40 + props.len());
            pkt.extend_from_slice(b"libudev\0");
            pkt.extend_from_slice(&0xfeed_cafe_u32.to_be_bytes());
            pkt.extend_from_slice(&40u32.to_ne_bytes());
            pkt.extend_from_slice(&40u32.to_ne_bytes());
            pkt.extend_from_slice(&(props.len() as u32).to_ne_bytes());
            pkt.extend_from_slice(&[0u8; 16]);
            pkt.extend_from_slice(props);
            let event = super::parse_udev(&pkt).unwrap();
            assert_eq!(event.action, "add");
            assert_eq!(event.subsystem, "usb");
            assert_eq!(event.devpath, "/devices/pci0000:00/usb1");
            assert!(super::parse_udev(b"change@/devices/usb1\0").is_none());
        }
    }
}

/// Speech output for the screen reader: speech-dispatcher's SSIP socket,
/// with espeak-ng as the fallback synthesizer. The SSIP dialogue itself is
/// the caller's; this module only finds, starts, and connects.
pub mod speech {
    use crate::net::UnixStream;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Child;

    /// speech-dispatcher's per-user socket under `runtime_dir`
    /// (`XDG_RUNTIME_DIR`), or `None` when that is missing or relative.
    /// `SPEECHD_ADDRESS` is not followed.
    pub fn dispatcher_socket(runtime_dir: Option<&Path>) -> Option<PathBuf> {
        crate::platform::speech::dispatcher_socket(runtime_dir)
    }

    /// Connects to the user's speech-dispatcher. `NotFound` or
    /// `ConnectionRefused` when it is not running.
    pub fn connect_dispatcher() -> io::Result<UnixStream> {
        crate::platform::speech::connect_dispatcher()
    }

    /// Starts speech-dispatcher in the background (`--spawn`, which exits
    /// at once when one already runs). The returned child exits once the
    /// daemon has forked; reap it, then connect again.
    pub fn start_dispatcher() -> io::Result<Child> {
        crate::platform::speech::start_dispatcher()
    }

    /// Starts espeak-ng reading the text to speak on its standard input
    /// (piped). `rate` runs from -100 (slowest) to 100 (fastest), and
    /// `language` picks a voice such as `en-gb`, or `en-gb+f3` with a
    /// variant, when it is a plain voice name. Closing standard input ends the utterance; killing the child
    /// stops it at once.
    pub fn start_synthesizer(rate: i32, language: Option<&str>) -> io::Result<Child> {
        crate::platform::speech::start_synthesizer(rate, language)
    }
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

    /// The presentation clock's identifier (a POSIX `clockid_t`), sent to
    /// Wayland clients as `wp_presentation.clock_id`.
    pub const MONOTONIC_CLOCK_ID: u32 = crate::platform::time::MONOTONIC_CLOCK_ID;

    /// Time since an arbitrary fixed point on the monotonic clock, which
    /// never jumps and is not slewed. Clients read the same clock, so the
    /// value is meaningful to them (unlike [`std::time::Instant`]).
    pub fn monotonic() -> std::time::Duration {
        crate::platform::time::monotonic()
    }
    /// Whole seconds since the Unix epoch on the wall clock (0 if the clock
    /// is set before 1970). Portable: it needs only `std`.
    pub fn now_unix_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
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
            let _: fn(&Path, &Path) -> io::Result<()> = b::fs::rename_noreplace;
            let _: fn(&Path) -> io::Result<b::fs::MappedFile> = b::fs::MappedFile::open;
            let _: fn(&b::fs::MappedFile) -> &[u8] = b::fs::MappedFile::bytes;
            let _: fn(Vec<u8>) -> std::path::PathBuf = b::fs::path_from_bytes;
            let _: fn(&FileType) -> bool = b::fs::is_socket;
            let _: fn(&FileType) -> bool = b::fs::is_block_device;
            let _: fn(&std::fs::Metadata) -> bool = b::fs::is_executable;
            let _: fn(&std::fs::Metadata) -> bool = b::fs::is_root_owned_and_protected;
            let _: fn(&std::fs::Metadata) -> u64 = b::fs::device_id;
            let _: fn(&std::fs::Metadata) -> u32 = b::fs::owner_id;
            let _: fn(&std::fs::Metadata) -> u32 = b::fs::mode_bits;
            let _: fn(&Path) -> io::Result<()> = b::fs::set_executable;
            let _: fn(&Path, u32) -> io::Result<()> = b::fs::set_mode;
            let _: fn(&Path) -> io::Result<()> = b::fs::create_private_dir;
            let _: fn(&Path) -> io::Result<File> = b::fs::create_private_file;
            let _: fn(&Path) -> io::Result<File> = b::fs::open_regular;
            let _: fn(&File) -> io::Result<()> = b::fs::sync_filesystem;
            let _: fn(&Path, u32, u32) -> io::Result<()> = b::fs::chown;
            let _: fn(&Path, &crate::session::User, u64, &mut b::fs::StuckReads) -> io::Result<Vec<u8>> =
                b::fs::read_as_user;
            let _: fn() -> b::fs::StuckReads = b::fs::StuckReads::new;
            let _: for<'a> fn(&'a b::fs::StuckReads) -> Vec<BorrowedFd<'a>> = b::fs::StuckReads::fds;
            let _: fn(&mut b::fs::StuckReads) = b::fs::StuckReads::reap;
            let _: fn(&Path, &Path) -> io::Result<()> = b::fs::symlink;
            let _: fn(&Path, u64) -> io::Result<File> = b::fs::open_untrusted_file;
            let _: fn(crate::fd::BorrowedFd<'_>) -> io::Result<std::path::PathBuf> = b::fs::fd_path;
            let _: fn(&Path) -> io::Result<crate::fs::FsSpace> = b::fs::statvfs;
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
            let _: fn(&UnixStream) -> Option<u32> = b::net::peer_pid;
            let _: fn(&UnixStream) -> Option<u32> = b::net::peer_uid;
            let _: fn(&UnixStream) -> Option<String> = b::net::peer_executable;
            let _: fn(&Path) -> io::Result<std::path::PathBuf> = b::fs::root_owned_file;
            let _: fn(u32) -> crate::process::ProcessOrigin = b::process::launch_origin;
            let _: fn(u32) -> Option<u32> = b::process::parent_pid;
            let _: fn(u32) -> Option<String> = b::process::name;
            let _: fn(&str) -> io::Result<File> = b::shm::memfd;
            let _: fn(&str) -> io::Result<File> = b::shm::sealable_memfd;
            let _: fn(&File) -> io::Result<()> = b::shm::seal;
            let _: fn(&File) -> io::Result<bool> = b::shm::is_sealed;
            let _: fn() -> io::Result<(File, File)> = b::pipe::nonblocking_read_pipe;
            let _: fn(BorrowedFd<'_>, usize) -> io::Result<()> = b::pipe::set_capacity;
            let _: fn(OwnedFd) -> Result<b::pipe::PeerWriter, OwnedFd> = b::pipe::PeerWriter::new;
            let _: fn(&b::pipe::PeerWriter, &[u8]) -> io::Result<usize> =
                b::pipe::PeerWriter::write;
            let _: fn(&mut [u8]) -> io::Result<()> = b::random::fill;
            let _: fn(&mut Command) -> io::Result<Child> = b::process::spawn;
            let _: fn(&mut Command, BorrowedFd<'_>, RawFd) -> io::Result<Child> =
                b::process::spawn_with_fd;
            let _: fn(&mut Command, crate::process::Confinement) -> io::Result<Child> =
                b::process::spawn_confined;
            let _: fn() -> u32 = b::process::user_id;
            let _: fn(&CStr, &[&CStr], &[(&CStr, &CStr)]) -> io::Result<b::pty::Pty> =
                b::pty::Pty::spawn;
            let _: fn(&b::pty::Pty) -> &File = b::pty::Pty::master;
            let _: fn(&b::pty::Pty, u16, u16, u16, u16) -> io::Result<()> = b::pty::Pty::resize;
            let _: fn(b::pty::Pty) -> io::Result<i32> = b::pty::Pty::wait;
            let _: fn(&b::pty::Pty) -> io::Result<OwnedFd> = b::pty::Pty::exit_notifier;
            let _: fn(b::pty::Pty) -> Option<b::pty::PtyChild> = b::pty::Pty::hang_up;
            let _: fn(b::pty::PtyChild) -> Option<b::pty::PtyChild> = b::pty::PtyChild::reap;
            fn pollable<T: std::os::fd::AsFd>() {}
            pollable::<b::pty::PtyChild>();
            let _: fn() -> io::Result<b::watch::DirectoryWatcher> =
                b::watch::DirectoryWatcher::empty;
            let _: fn(&b::watch::DirectoryWatcher, &Path) -> io::Result<()> =
                b::watch::DirectoryWatcher::add;
            let _: fn(&Path) -> io::Result<b::watch::DirectoryWatcher> =
                b::watch::DirectoryWatcher::new;
            let _: fn(&mut b::watch::DirectoryWatcher) -> io::Result<bool> =
                b::watch::DirectoryWatcher::changed;
            let _: fn(&mut b::watch::DirectoryWatcher, &std::ffi::OsStr) -> io::Result<bool> =
                b::watch::DirectoryWatcher::changed_named;
            let _: fn() -> io::Result<Vec<crate::route::Link>> = b::route::links;
            let _: fn() -> io::Result<String> = b::route::hostname;
            let _: fn() -> io::Result<b::route::Monitor> = b::route::Monitor::open;
            let _: fn() -> io::Result<b::route::Monitor> = b::route::Monitor::links_only;
            let _: fn(&mut b::route::Monitor) -> io::Result<bool> = b::route::Monitor::changed;
            let _: fn(&str) -> io::Result<crate::users::User> = b::users::by_name;
            let _: fn(u32) -> io::Result<crate::users::User> = b::users::by_uid;
            let _: fn(&mut dyn FnMut(&crate::users::User) -> bool, usize) -> Vec<crate::users::User> =
                b::users::list;
            let _: fn(&str) -> io::Result<crate::users::Group> = b::users::group;
            let _: fn(&str, &str) -> io::Result<b::session::Pam> = b::session::Pam::start;
            let _: fn(&mut b::session::Pam, &str) -> io::Result<()> = b::session::Pam::set_tty;
            let _: fn(&mut b::session::Pam, &str, &str) -> io::Result<()> =
                b::session::Pam::set_env;
            let _: fn(&b::session::Pam) -> Vec<(String, String)> = b::session::Pam::env;
            let _: fn(&b::session::Pam) -> bool = b::session::Pam::wrong_credentials;
            let _: fn(&b::session::Pam) -> io::Result<String> = b::session::Pam::user;
            let _: fn(
                &crate::session::User,
                &Path,
                &[(String, String)],
                &[String],
                Option<BorrowedFd<'_>>,
            ) -> io::Result<Child> = b::session::spawn;
            let _: fn(&Path) -> io::Result<()> = b::session::release_tty;
            let _: fn() -> io::Result<u16> = b::session::free_vt;
            let _: fn(u16) -> io::Result<()> = b::session::activate_vt;
            let _: fn() -> io::Result<u16> = b::session::active_vt;
            let _: fn() -> Option<crate::power::Battery> = b::power::battery;
            let _: fn(crate::power::SystemAction) -> io::Result<Option<Child>> = b::power::perform;
            let _: fn() -> io::Result<crate::system::CpuTimes> = b::system::cpu_times;
            let _: fn() -> io::Result<Vec<crate::system::CpuTimes>> = b::system::per_cpu_times;
            let _: fn() -> io::Result<f32> = b::system::cpu_freq_scale;
            let _: fn() -> io::Result<Vec<f32>> = b::system::per_cpu_freq_scales;
            let _: fn() -> io::Result<crate::system::Memory> = b::system::memory;
            let _: fn() -> io::Result<crate::system::DetailedMemory> = b::system::detailed_memory;
            let _: fn() -> io::Result<Vec<crate::system::ProcessUsage>> = b::system::processes;
            let _: fn() -> io::Result<Vec<crate::system::ProcessInfo>> = b::system::detailed_processes;
            let _: fn(&str) -> io::Result<crate::system::CgroupUsage> = b::system::cgroup_usage;
            let _: fn() -> io::Result<u64> = b::system::gpu_memory_kib;
            let _: fn() -> io::Result<Vec<crate::system::DiskStat>> = b::system::disk_stats;
            let _: fn() -> io::Result<Vec<crate::system::NetStat>> = b::system::net_stats;
            let _: fn() -> io::Result<Vec<crate::system::GpuStat>> = b::system::gpu_stats;
            let _: fn() -> io::Result<crate::system::PowerStat> = b::system::power_stats;
            let _: fn() -> io::Result<crate::system::SystemSummary> = b::system::system_summary;
            let _: fn() -> Option<u8> = b::power::brightness;
            let _: fn(u8) -> io::Result<()> = b::power::set_brightness;
            let _: fn() -> Option<crate::power::Backlight> = b::power::backlight;
            let _: fn() -> Option<crate::power::ChargeLimit> = b::power::charge_limit;
            let _: fn(bool) -> io::Result<()> = b::power::set_charge_limit;
            let _: fn() -> Option<crate::power::PlatformProfile> = b::power::platform_profile;
            let _: fn(&str) -> io::Result<()> = b::power::set_platform_profile;
            let _: fn() -> io::Result<b::rfkill::Rfkill> = b::rfkill::Rfkill::open;
            let _: fn(&mut b::rfkill::Rfkill) -> io::Result<bool> = b::rfkill::Rfkill::read;
            let _: fn(&b::rfkill::Rfkill) -> &[crate::rfkill::Radio] = b::rfkill::Rfkill::radios;
            let _: fn(&mut b::rfkill::Rfkill, Option<crate::rfkill::RadioKind>, bool) -> io::Result<()> =
                b::rfkill::Rfkill::set_blocked;
            let _: fn() -> io::Result<b::crash::CrashWatcher> = b::crash::CrashWatcher::open;
            let _: fn(&mut b::crash::CrashWatcher) -> io::Result<bool> =
                b::crash::CrashWatcher::changed;
            let _: fn(&b::crash::CrashWatcher) -> io::Result<Vec<crate::crash::Crash>> =
                b::crash::CrashWatcher::crashes;
            let _: fn(&b::crash::CrashWatcher, &crate::crash::Crash) -> Command =
                b::crash::CrashWatcher::report_command;
            let _: fn() -> Option<crate::time::LocalTime> = b::time::local_time;
            let _: fn() -> std::time::Duration = b::time::monotonic;
            let _: u32 = b::time::MONOTONIC_CLOCK_ID;
            let _: fn(Option<&Path>) -> Option<std::path::PathBuf> = b::speech::dispatcher_socket;
            let _: fn() -> io::Result<UnixStream> = b::speech::connect_dispatcher;
            let _: fn() -> io::Result<Child> = b::speech::start_dispatcher;
            let _: fn(i32, Option<&str>) -> io::Result<Child> = b::speech::start_synthesizer;
            let _: fn() -> io::Result<b::secret_session::KeyPair> = b::secret_session::KeyPair::generate;
            let _: fn(&b::secret_session::KeyPair) -> &[u8] = b::secret_session::KeyPair::public_key;
            let _: fn(b::secret_session::KeyPair, &[u8]) -> io::Result<b::secret_session::SessionKey> =
                b::secret_session::KeyPair::derive;
            let _: fn(&b::secret_session::SessionKey, &[u8]) -> io::Result<crate::secret_session::Encrypted> =
                b::secret_session::SessionKey::encrypt;
            let _: fn(&b::secret_session::SessionKey, &[u8], &[u8]) -> io::Result<Vec<u8>> =
                b::secret_session::SessionKey::decrypt;
            let _: fn() -> io::Result<b::uevent::UeventSocket> = b::uevent::UeventSocket::open;
            let _: fn(&str) -> io::Result<b::uevent::UeventSocket> =
                b::uevent::UeventSocket::open_subsystem;
            let _: fn(&mut b::uevent::UeventSocket) -> io::Result<Option<crate::uevent::Uevent>> =
                b::uevent::UeventSocket::read;
            let _: fn(BorrowedFd<'_>, usize, u64) -> io::Result<b::shm::Mapping> =
                b::shm::Mapping::new;
            let _: fn(&b::shm::Mapping) -> &[u8] = b::shm::Mapping::bytes;
            let _: fn(&mut b::shm::Mapping) -> &mut [u8] = b::shm::Mapping::bytes_mut;
            let _: fn(&mut b::shm::Mapping) -> &mut [u32] = b::shm::Mapping::pixels_mut;
            let _: fn(crate::fd::OwnedFd) -> io::Result<crate::net::UnixListener> =
                b::net::listener_from_fd;
            let _: fn(crate::fd::RawFd) -> io::Result<crate::net::UnixStream> =
                b::net::take_inherited_stream;
            let _: fn(&mut [u32]) = b::shm::zero_pixels;
            let _: fn(&std::fs::File, u64, usize, &mut [u32], usize, usize) -> io::Result<()> =
                b::shm::read_pixel_rows;
            let _: fn(&mut [crate::poll::PollFd<'_>], Option<std::time::Duration>) -> io::Result<usize> =
                b::poll::wait;
            let _: fn() -> io::Result<b::poll::Waker> = b::poll::Waker::new;
            let _: fn(&b::poll::Waker) = b::poll::Waker::wake;
            let _: fn(&b::poll::Waker) -> bool = b::poll::Waker::drain;
            let _: fn(&Child) -> io::Result<OwnedFd> = b::process::exit_notifier;
            let _: fn() -> io::Result<()> = b::process::return_large_allocations;
            let _: fn() = b::process::trim_heap;
            let _: fn(u32, crate::process::ProcessSignal) -> io::Result<()> =
                b::process::signal_process;
            let _: fn(u32, u64, crate::process::ProcessSignal) -> io::Result<()> =
                b::process::signal_process_started;
            let _: fn() -> usize = b::process::efficiency_core_count;
            let _: fn() -> io::Result<bool> = b::process::prefer_efficiency_cores;
            let _: fn(std::time::Duration) -> io::Result<()> = b::process::set_timer_slack;
            let _: fn() -> io::Result<u64> = b::process::raise_open_file_limit;
            let _: fn(&[crate::signal::Signal]) -> io::Result<b::signal::SignalStream> =
                b::signal::SignalStream::new;
            let _: fn(&mut b::signal::SignalStream) -> io::Result<Option<crate::signal::Signal>> =
                b::signal::SignalStream::read;
            let _: fn(&Path) -> io::Result<b::drm::Card> = b::drm::Card::open;
            let _: fn(&b::drm::Card) -> io::Result<Vec<b::drm::Output>> = b::drm::Card::outputs;
            let _: fn(&b::drm::Card, u32, u32) -> io::Result<b::drm::Framebuffer> =
                b::drm::Card::create_framebuffer;
            let _: fn(&b::drm::Card, b::drm::Framebuffer) = b::drm::Card::destroy_framebuffer;
            let _: fn(&b::drm::Card, &b::drm::Output, Option<&b::drm::Framebuffer>) -> io::Result<()> =
                b::drm::Card::set_crtc;
            let _: fn(&b::drm::Card, &b::drm::Output, &b::drm::Framebuffer) -> io::Result<()> =
                b::drm::Card::page_flip;
            let _: fn(&b::drm::Card, &b::drm::Output, &b::drm::Framebuffer) -> io::Result<()> =
                b::drm::Card::page_flip_async;
            let _: fn(&b::drm::Card) -> bool = b::drm::Card::async_flips;
            let _: fn(&b::drm::Card, &b::drm::Output) -> io::Result<Vec<(u32, u64)>> =
                b::drm::Card::scanout_formats;
            let _: fn(&b::drm::Card, &mut b::drm::Output, u32) -> io::Result<()> =
                b::drm::Card::set_refresh;
            let _: fn(&b::drm::Output) -> u32 = b::drm::Output::refresh_mhz;
            let _: fn(&b::drm::Output) -> Vec<u32> = b::drm::Output::refresh_rates;
            let _: fn(&b::drm::Card) -> io::Result<Vec<crate::drm::Flip>> =
                b::drm::Card::read_flip_events;
            let _: fn(&b::drm::Card, bool) -> io::Result<()> = b::drm::Card::set_master;
            let _: fn(&b::drm::Card, &b::drm::Output) -> io::Result<b::drm::CrtcState> =
                b::drm::Card::save_crtc;
            let _: fn(&b::drm::Card, &b::drm::CrtcState) -> io::Result<()> =
                b::drm::Card::restore_crtc;
            let _: fn(&b::drm::Framebuffer) -> u32 = b::drm::Framebuffer::pitch;
            let _: fn(&mut b::drm::Framebuffer) -> &mut [u8] = b::drm::Framebuffer::bytes_mut;
            let _: fn(&mut b::drm::Framebuffer) -> &mut [u32] = b::drm::Framebuffer::pixels_mut;
            let _: fn(&b::drm::Card) -> io::Result<b::drm::Cursor> = b::drm::Card::create_cursor;
            let _: fn(&b::drm::Card) -> io::Result<b::drm::SyncobjDevice> =
                b::drm::Card::syncobj_device;
            let _: fn(u64) -> io::Result<b::drm::SyncobjDevice> = b::drm::SyncobjDevice::open_device;
            let _: fn(&b::drm::Card, &crate::gpu::DmabufRef<'_>) -> io::Result<b::drm::Framebuffer> =
                b::drm::Card::import_framebuffer;
            let _: fn(&b::drm::Card) -> io::Result<u64> = b::drm::Card::device_number;
            let _: fn(&b::drm::Card, &b::drm::Output) -> io::Result<u32> = b::drm::Card::gamma_size;
            let _: fn(&b::drm::Card, &b::drm::Output) -> io::Result<[Vec<u16>; 3]> =
                b::drm::Card::gamma;
            let _: fn(&b::drm::Card, &b::drm::Output, &[u16], &[u16], &[u16]) -> io::Result<()> =
                b::drm::Card::set_gamma;
            let _: fn(&b::drm::Card, &b::drm::Output) -> bool = b::drm::Card::has_color_matrix;
            let _: fn(&b::drm::Card, &b::drm::Output, Option<[[f64; 3]; 3]>) -> io::Result<()> =
                b::drm::Card::set_color_matrix;
            let _: fn(&b::drm::Card, &b::drm::Output) -> io::Result<Option<Vec<u8>>> =
                b::drm::Card::edid;
            let _: fn(&b::drm::Card, &b::drm::Output) -> bool = b::drm::Card::hdr_capable;
            let _: fn(&b::drm::Card, &b::drm::Output, Option<&crate::drm::HdrMetadata>) -> io::Result<()> =
                b::drm::Card::set_hdr;
            let _: fn(&b::drm::Card, b::drm::Cursor) = b::drm::Card::destroy_cursor;
            let _: fn(&b::drm::Card, &b::drm::Output, Option<&b::drm::Cursor>) -> io::Result<()> =
                b::drm::Card::show_cursor;
            let _: fn(&b::drm::Card, &b::drm::Output, i32, i32) -> io::Result<()> =
                b::drm::Card::move_cursor;
            let _: fn(&b::drm::Cursor) -> (u32, u32) = b::drm::Cursor::size;
            let _: fn(&b::drm::Cursor) -> u32 = b::drm::Cursor::pitch;
            let _: fn(&mut b::drm::Cursor) -> &mut [u8] = b::drm::Cursor::bytes_mut;
            let _: usize = b::gpu::PUSH_BYTES;
            let _: fn(Option<u64>, bool) -> io::Result<b::gpu::Device> = b::gpu::Device::open;
            let _: fn(Option<u64>) -> io::Result<b::gpu::Device> = b::gpu::Device::open_hardware;
            let _: fn(&b::gpu::Device) -> &str = b::gpu::Device::name;
            let _: fn(&b::gpu::Device) = b::gpu::Device::release_completed;
            let _: fn(&b::gpu::Device, std::time::Instant) -> Option<std::time::Instant> =
                b::gpu::Device::trim_uploads;
            let _: fn(&b::gpu::Device) -> Option<u64> = b::gpu::Device::primary_node;
            let _: fn(&b::gpu::Device) -> Option<u64> = b::gpu::Device::render_node;
            let _: fn(&b::gpu::Device, crate::gpu::Format) -> Vec<u64> = b::gpu::Device::texture_modifiers;
            let _: fn(&b::gpu::Device, crate::gpu::Format) -> Vec<u64> = b::gpu::Device::scanout_modifiers;
            let _: fn(&b::gpu::Device, u32, u32, crate::gpu::Format) -> io::Result<b::gpu::Image> =
                b::gpu::Device::create_image;
            let _: fn(&b::gpu::Device, u32, u32, crate::gpu::Format, u64) -> io::Result<(b::gpu::Image, crate::gpu::Dmabuf)> =
                b::gpu::Device::create_scanout;
            let _: fn(&b::gpu::Device, &crate::gpu::DmabufRef<'_>) -> io::Result<b::gpu::Image> =
                b::gpu::Device::import_dmabuf;
            let _: fn(&b::gpu::Device, &crate::gpu::DmabufRef<'_>) -> io::Result<b::gpu::Image> =
                b::gpu::Device::import_dmabuf_readable;
            let _: fn(&b::gpu::Device, &[u32], &[u32], crate::gpu::Blend) -> io::Result<b::gpu::Pipeline> =
                b::gpu::Device::create_pipeline;
            let _: fn(&b::gpu::Device) -> io::Result<b::gpu::Frame> = b::gpu::Device::begin_frame;
            let _: fn(&b::gpu::Device, &b::gpu::Image) -> io::Result<Vec<u32>> = b::gpu::Device::read_pixels;
            let _: fn(&b::gpu::Device, &b::gpu::Image, &mut Vec<u32>) -> io::Result<()> = b::gpu::Device::read_pixels_into;
            let _: fn(&b::gpu::Image) -> u32 = b::gpu::Image::width;
            let _: fn(&b::gpu::Image) -> u32 = b::gpu::Image::height;
            let _: fn(&b::gpu::Image) -> crate::gpu::Format = b::gpu::Image::format;
            let _: fn(&mut b::gpu::Frame, &b::gpu::Image, u32, u32, u32, u32, &[u32], usize) -> io::Result<()> =
                b::gpu::Frame::upload;
            let _: fn(&mut b::gpu::Frame, &b::gpu::Image, &b::gpu::Image, &[crate::gpu::CopiedPart]) -> io::Result<bool> =
                b::gpu::Frame::copy_parts;
            let _: fn(&mut b::gpu::Frame, &b::gpu::Image) = b::gpu::Frame::prepare_sample;
            let _: fn(&mut b::gpu::Frame, &b::gpu::Image, (i32, i32, u32, u32), Option<[f32; 4]>) =
                b::gpu::Frame::render;
            let _: fn(&mut b::gpu::Frame, i32, i32, u32, u32) = b::gpu::Frame::scissor;
            let _: fn(&mut b::gpu::Frame, &b::gpu::Pipeline, &[&b::gpu::Image], &[u8]) = b::gpu::Frame::draw;
            let _: fn(&mut b::gpu::Frame, i32, i32, u32, u32, [f32; 4]) = b::gpu::Frame::clear;
            let _: fn(b::gpu::Frame) -> io::Result<Option<OwnedFd>> = b::gpu::Frame::submit;
            let _: fn(&mut b::gpu::Frame, OwnedFd) -> io::Result<()> = b::gpu::Frame::wait;
            let _: fn(BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> = b::gpu::read_fence;
            let _: fn(BorrowedFd<'_>, OwnedFd) -> io::Result<()> = b::gpu::write_fence;
            let _: fn(crate::input::InputConfig) -> io::Result<b::input::InputSession> =
                b::input::InputSession::open;
            let _: fn(&b::input::InputSession) -> usize = b::input::InputSession::device_count;
            let _: fn(&b::input::InputSession) -> Vec<String> =
                b::input::InputSession::device_names;
            let _: fn(&mut b::input::InputSession, crate::input::InputConfig) =
                b::input::InputSession::configure;
            let _: fn(&mut b::input::InputSession, crate::input::KeyboardLeds) =
                b::input::InputSession::set_leds;
            let _: fn(&mut b::input::InputSession) = b::input::InputSession::suspend;
            let _: fn(&mut b::input::InputSession) -> io::Result<()> =
                b::input::InputSession::resume;
            let _: fn(
                &mut b::input::InputSession,
                &mut Vec<crate::input::SeatEvent>,
            ) -> io::Result<()> = b::input::InputSession::read;
            let _: fn(&b::input::InputSession) -> bool = b::input::InputSession::has_touch;
            let _: fn(&Path) -> io::Result<b::input::InputDevice> = b::input::InputDevice::open;
            let _: fn(&b::input::InputDevice) -> String = b::input::InputDevice::name;
            let _: fn(&b::input::InputDevice, u16, u16) -> bool =
                b::input::InputDevice::supports;
            let _: fn(&b::input::InputDevice, u16) -> bool = b::input::InputDevice::has_property;
            let _: fn(&b::input::InputDevice, u16) -> Option<crate::input::AbsRange> =
                b::input::InputDevice::abs_range;
            let _: fn(&b::input::InputDevice, bool) -> io::Result<()> = b::input::InputDevice::grab;
            let _: fn(&mut b::input::InputDevice, crate::input::KeyboardLeds) -> io::Result<()> =
                b::input::InputDevice::set_leds;
            let _: fn(
                &mut b::input::InputDevice,
                &mut Vec<crate::input::RawInputEvent>,
            ) -> io::Result<()> = b::input::InputDevice::read;
            let _: fn() -> io::Result<b::vt::Console> = b::vt::Console::open_controlling;
            let _: fn() -> io::Result<b::vt::ActiveVtWatch> = b::vt::ActiveVtWatch::open;
            let _: fn(&mut b::vt::ActiveVtWatch) -> io::Result<u16> = b::vt::ActiveVtWatch::active;
            let _: fn(&Path) -> io::Result<OwnedFd> = b::input::open_seat_device;
            let _: fn(BorrowedFd<'_>) -> io::Result<()> = b::input::revoke_device;
            let _: fn(&b::vt::Console) -> u16 = b::vt::Console::number;
            let _: fn(&mut b::vt::Console) -> io::Result<()> = b::vt::Console::enter_graphics;
            let _: fn(&b::vt::Console) -> io::Result<()> = b::vt::Console::acknowledge_release;
            let _: fn(&b::vt::Console) -> io::Result<()> = b::vt::Console::acknowledge_acquire;
            let _: fn(&b::vt::Console, u16) -> io::Result<()> = b::vt::Console::switch_to;
            let _: fn(&mut b::vt::Console) = b::vt::Console::keep_graphics_on_drop;
            let _: fn(&mut b::vt::Console) = b::vt::Console::restore;
            let _: fn() -> io::Result<Vec<crate::alsa::MixerCard>> = b::alsa::cards;
            let _: fn(u32, u32) -> io::Result<()> = b::alsa::set_playback_volume;
            let _: fn(u32, bool) -> io::Result<()> = b::alsa::set_playback_muted;
            let _: fn(u32, u32) -> io::Result<()> = b::alsa::set_capture_volume;
            let _: fn(u32, bool) -> io::Result<()> = b::alsa::set_capture_muted;
            let _: fn(u32) -> io::Result<b::alsa::ControlMonitor> = b::alsa::ControlMonitor::open;
            let _: fn(&mut b::alsa::ControlMonitor) -> io::Result<bool> =
                b::alsa::ControlMonitor::drain;
            let _: fn(&crate::xkb::RuleNames<'_>) -> io::Result<b::xkb::Keymap> =
                b::xkb::Keymap::from_names;
            let _: fn(&str) -> io::Result<b::xkb::Keymap> = b::xkb::Keymap::from_string;
            let _: fn(&b::xkb::Keymap) -> io::Result<String> = b::xkb::Keymap::to_string;
            let _: fn(&b::xkb::Keymap) -> u32 = b::xkb::Keymap::num_layouts;
            let _: fn(&b::xkb::Keymap, u32) -> Option<String> = b::xkb::Keymap::layout_name;
            let _: fn(&b::xkb::Keymap) -> io::Result<b::xkb::State> = b::xkb::Keymap::new_state;
            let _: fn(&b::xkb::Keymap, &str) -> io::Result<b::xkb::ComposeState> =
                b::xkb::Keymap::new_compose;
            let _: fn(&mut b::xkb::State, u32, bool) -> bool = b::xkb::State::update_key;
            let _: fn(&mut b::xkb::State, u32, u32, u32, u32, u32, u32) =
                b::xkb::State::update_mask;
            let _: fn(&mut b::xkb::State, u32) = b::xkb::State::set_locked_layout;
            let _: fn(&b::xkb::State) -> crate::xkb::ModifiersState = b::xkb::State::modifiers;
            let _: fn(&b::xkb::State) -> crate::input::KeyboardLeds = b::xkb::State::leds;
            let _: fn(&b::xkb::State, &str) -> bool = b::xkb::State::mod_active;
            let _: fn(&b::xkb::State, u32) -> u32 = b::xkb::State::key_sym;
            let _: fn(&b::xkb::State, u32) -> Option<String> = b::xkb::State::key_utf8;
            let _: fn(&b::xkb::State, u32, u32, u32) -> Option<char> =
                b::xkb::State::key_level_char;
            let _: fn(&mut b::xkb::ComposeState, u32) -> crate::xkb::ComposeStatus =
                b::xkb::ComposeState::feed;
            let _: fn(&mut b::xkb::ComposeState) = b::xkb::ComposeState::reset;
        })+};
    }

    #[test]
    fn luna_stub_mirrors_every_linux_signature() {
        assert_backend_signatures!(linux, luna);
    }

    /// Linux-only APIs (X11 apps): pinned here, absent from the LunaOS
    /// stub on purpose.
    #[test]
    fn linux_only_signatures() {
        use crate::linux as b;
        use b::fd::BorrowedFd;
        let _: fn(&mut Command, &[BorrowedFd<'_>]) -> io::Result<Child> =
            b::process::spawn_with_fds;
        let _: fn() -> io::Result<b::x11::X11Sockets> = b::x11::X11Sockets::bind;
        let _: fn(&b::x11::X11Sockets) -> u32 = b::x11::X11Sockets::display;
        let _: fn(&b::x11::X11Sockets) -> &[b::net::UnixListener] = b::x11::X11Sockets::listeners;
        let _: fn(&b::x11::X11Sockets) -> io::Result<bool> = b::x11::X11Sockets::has_clients;
    }
}

/// Direct hardware audio mixer (Linux kernel ALSA control devices).
pub mod alsa {
    pub use crate::platform::alsa::ControlMonitor;

    /// One sound card's primary playback and capture mixer state.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct MixerCard {
        pub card: u32,
        pub name: String,
        pub description: String,
        pub has_playback: bool,
        pub playback_percent: u32,
        pub playback_muted: bool,
        pub has_capture: bool,
        pub capture_percent: u32,
        pub capture_muted: bool,
    }

    pub fn cards() -> std::io::Result<Vec<MixerCard>> {
        crate::platform::alsa::cards()
    }

    pub fn set_playback_volume(card: u32, percent: u32) -> std::io::Result<()> {
        crate::platform::alsa::set_playback_volume(card, percent)
    }

    pub fn set_playback_muted(card: u32, muted: bool) -> std::io::Result<()> {
        crate::platform::alsa::set_playback_muted(card, muted)
    }

    pub fn set_capture_volume(card: u32, percent: u32) -> std::io::Result<()> {
        crate::platform::alsa::set_capture_volume(card, percent)
    }

    pub fn set_capture_muted(card: u32, muted: bool) -> std::io::Result<()> {
        crate::platform::alsa::set_capture_muted(card, muted)
    }
}

/// Full XKB keymap compilation, modifier/group/LED tracking, and Compose
/// sequences (backed by runtime-loaded `libxkbcommon.so.0` on Linux).
pub mod xkb {
    pub use crate::platform::xkb::{ComposeState, Keymap, State};

    /// RMLVO (rules, model, layout, variant, options) names for keymap compilation.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct RuleNames<'a> {
        pub rules: Option<&'a str>,
        pub model: Option<&'a str>,
        pub layout: Option<&'a str>,
        pub variant: Option<&'a str>,
        pub options: Option<&'a str>,
    }

    /// Serialized Wayland `wl_keyboard.modifiers` state.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct ModifiersState {
        pub depressed: u32,
        pub latched: u32,
        pub locked: u32,
        pub group: u32,
    }

    /// Result of feeding one keysym into an XKB Compose state machine.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum ComposeStatus {
        Nothing,
        Composing,
        Composed(String),
        Cancelled,
    }
}
