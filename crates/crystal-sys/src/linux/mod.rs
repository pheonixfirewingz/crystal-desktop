//! Linux implementation of the Crystal OS boundary.

mod bytes;
pub mod drm;
mod ffi;
pub mod gpu;
pub mod input;
mod libinput;
pub mod net;
pub mod pty;
mod vk;
pub mod vt;
pub mod x11;
pub mod xkb;

pub mod fd {
    pub use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
}

pub mod fs {
    pub use std::os::unix::fs::FileExt;

    /// A read-only `MAP_PRIVATE` mapping of a whole file, unmapped on drop.
    #[derive(Debug)]
    pub struct MappedFile {
        address: *mut u8,
        length: usize,
    }

    // SAFETY: the mapping is read-only and owned by this value.
    unsafe impl Send for MappedFile {}
    // SAFETY: only immutable views are handed out.
    unsafe impl Sync for MappedFile {}

    impl MappedFile {
        pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
            use std::os::fd::AsRawFd;
            let file = std::fs::File::open(path)?;
            let length = usize::try_from(file.metadata()?.len())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            if length == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "empty file",
                ));
            }
            // SAFETY: a null hint with a live descriptor asks for a fresh
            // read-only private region.
            let address = unsafe {
                super::ffi::mmap(
                    std::ptr::null_mut(),
                    length,
                    super::ffi::PROT_READ,
                    super::ffi::MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            }?;
            Ok(Self { address, length })
        }

        pub fn bytes(&self) -> &[u8] {
            // SAFETY: the region is mapped readable for `length` bytes while
            // `self` lives.
            unsafe { std::slice::from_raw_parts(self.address, self.length) }
        }
    }

    impl Drop for MappedFile {
        fn drop(&mut self) {
            // SAFETY: address/length describe the mapping made by `open`.
            let _ = unsafe { super::ffi::munmap(self.address, self.length) };
        }
    }

    pub fn rename_noreplace(
        source: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<()> {
        use super::ffi;
        use std::ffi::CString;
        let (from, to) = (source, target);
        let path = |path: &std::path::Path| {
            CString::new(path.as_os_str().as_encoded_bytes())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
        };
        const RENAME_NOREPLACE: u32 = 1;
        let source = path(source)?;
        let target = path(target)?;
        // SAFETY: both path pointers are valid NUL-terminated strings for the call.
        let renamed = unsafe {
            ffi::renameat2(
                ffi::AT_FDCWD,
                source.as_ptr(),
                ffi::AT_FDCWD,
                target.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        or_rename_checked(renamed, from, to)
    }

    /// Retries a `renameat2` that failed because the filesystem does not
    /// know `RENAME_NOREPLACE`. `EINVAL` also means a directory moved into
    /// itself; the plain rename then fails the same way.
    fn or_rename_checked(
        renamed: std::io::Result<()>,
        source: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<()> {
        use super::ffi;
        use std::io::ErrorKind;
        match renamed {
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ffi::EINVAL | ffi::ENOSYS | ffi::EOPNOTSUPP)
                ) => {}
            result => return result,
        }
        // A hard link never replaces its target, so this cannot overwrite a
        // file created meanwhile. Filesystems without links fall through.
        if std::fs::symlink_metadata(source)?.is_file() {
            match std::fs::hard_link(source, target) {
                Ok(()) => {
                    return std::fs::remove_file(source).inspect_err(|_| {
                        let _ = std::fs::remove_file(target);
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(error),
                Err(_) => {}
            }
        }
        match std::fs::symlink_metadata(target) {
            Ok(_) => Err(ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == ErrorKind::NotFound => std::fs::rename(source, target),
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    mod rename_tests {
        use super::super::ffi;
        use super::*;
        use std::io::{Error, ErrorKind};

        #[test]
        fn private_files_start_private() {
            use std::os::unix::fs::PermissionsExt;
            let root = std::env::temp_dir().join(format!("crystal-private-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            create_private_dir(&root).unwrap();
            let file = create_private_file(&root.join("file")).unwrap();
            let mode = |meta: std::fs::Metadata| meta.permissions().mode() & 0o777;
            assert_eq!(mode(std::fs::metadata(&root).unwrap()), 0o700);
            assert_eq!(mode(file.metadata().unwrap()), 0o600);
            assert!(create_private_file(&root.join("file")).is_err());
            sync_filesystem(&file).unwrap();
            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn renames_without_noreplace_support_never_overwrite() {
            let root = std::env::temp_dir().join(format!("crystal-rename-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("dir/inner")).unwrap();
            let path = |name: &str| root.join(name);
            std::fs::write(path("file"), b"new").unwrap();
            std::fs::write(path("taken"), b"kept").unwrap();
            for code in [ffi::EINVAL, ffi::ENOSYS, ffi::EOPNOTSUPP] {
                let refused = || Err(Error::from_raw_os_error(code));
                // Files and directories move to free names only.
                or_rename_checked(refused(), &path("file"), &path("moved")).unwrap();
                or_rename_checked(refused(), &path("moved"), &path("file")).unwrap();
                or_rename_checked(refused(), &path("dir"), &path("renamed")).unwrap();
                or_rename_checked(refused(), &path("renamed"), &path("dir")).unwrap();
                for source in ["file", "dir"] {
                    let error =
                        or_rename_checked(refused(), &path(source), &path("taken")).unwrap_err();
                    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
                }
            }
            assert_eq!(std::fs::read(path("file")).unwrap(), b"new");
            assert_eq!(std::fs::read(path("taken")).unwrap(), b"kept");
            assert!(path("dir/inner").is_dir());
            // Moving a directory into itself still fails, and other errors
            // are not retried.
            let error = rename_noreplace(&path("dir"), &path("dir/inner/again")).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(ffi::EINVAL));
            let denied = or_rename_checked(
                Err(Error::from_raw_os_error(ffi::EPERM)),
                &path("file"),
                &path("moved"),
            );
            assert_eq!(denied.unwrap_err().raw_os_error(), Some(ffi::EPERM));
            assert!(path("file").exists() && !path("moved").exists());
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    pub fn path_from_bytes(bytes: Vec<u8>) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes).into()
    }

    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        std::os::unix::fs::FileTypeExt::is_socket(kind)
    }

    pub fn is_block_device(kind: &std::fs::FileType) -> bool {
        std::os::unix::fs::FileTypeExt::is_block_device(kind)
    }

    pub fn is_executable(metadata: &std::fs::Metadata) -> bool {
        std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0
    }

    pub fn device_id(metadata: &std::fs::Metadata) -> u64 {
        std::os::unix::fs::MetadataExt::dev(metadata)
    }

    pub fn owner_id(metadata: &std::fs::Metadata) -> u32 {
        std::os::unix::fs::MetadataExt::uid(metadata)
    }

    pub fn mode_bits(metadata: &std::fs::Metadata) -> u32 {
        std::os::unix::fs::MetadataExt::mode(metadata) & 0o7777
    }

    pub fn is_root_owned_and_protected(metadata: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        metadata.uid() == 0 && metadata.mode() & 0o022 == 0
    }

    pub fn symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    pub fn set_executable(path: &std::path::Path) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        let mode = permissions.mode();
        permissions.set_mode(mode | (mode & 0o444) >> 2);
        std::fs::set_permissions(path, permissions)
    }

    pub fn set_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    pub fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }

    pub fn create_private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    pub fn open_regular(path: &std::path::Path) -> std::io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK makes opening a FIFO with no writer return at once;
        // it has no effect on reads from a regular file.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(super::ffi::O_NONBLOCK | super::ffi::O_NOCTTY)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        Ok(file)
    }

    pub fn sync_filesystem(file: &std::fs::File) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        super::ffi::syncfs(file.as_raw_fd())
    }

    pub fn chown(path: &std::path::Path, uid: u32, gid: u32) -> std::io::Result<()> {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))
    }

    /// How long a read on a user's behalf may take before it is killed.
    const READ_AS_USER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);
    /// How long a finished or killed read may take to exit before it is
    /// left behind.
    const READ_AS_USER_REAP_GRACE: std::time::Duration = std::time::Duration::from_millis(200);
    /// Reads left behind, stuck in a filesystem that never answers; at most
    /// this many at once.
    const MAX_STUCK_READS: usize = 8;

    /// Read children left behind by `read_as_user`, already killed, each
    /// with its pidfd. The owner polls `fds` with the rest of its event
    /// loop and calls `reap` when one is readable.
    #[derive(Debug, Default)]
    pub struct StuckReads {
        children: Vec<(std::process::Child, std::os::fd::OwnedFd)>,
    }

    impl StuckReads {
        pub fn new() -> Self {
            Self::default()
        }

        /// Readable once a stuck child has exited.
        pub fn fds(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
            self.children
                .iter()
                .map(|(_, exit)| std::os::fd::AsFd::as_fd(exit))
                .collect()
        }

        /// Reaps the children that have exited.
        pub fn reap(&mut self) {
            self.children
                .retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
        }

        pub fn len(&self) -> usize {
            self.children.len()
        }

        pub fn is_empty(&self) -> bool {
            self.children.is_empty()
        }

        /// Keeps a stuck child to reap later, after killing it. Without a
        /// pidfd to watch it is waited for here instead, as a last resort.
        pub(crate) fn abandon(&mut self, mut child: std::process::Child) {
            let _ = child.kill();
            match super::process::exit_notifier(&child) {
                Ok(exit) => self.children.push((child, exit)),
                Err(_) => {
                    let _ = child.wait();
                }
            }
        }
    }

    /// Waits for `child` to exit for at most `grace`, through its pidfd.
    pub(crate) fn reap_within(
        child: &mut std::process::Child,
        grace: std::time::Duration,
    ) -> Option<std::process::ExitStatus> {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if let Ok(exit) = super::process::exit_notifier(child) {
            let mut fds = [crate::poll::PollFd::readable(std::os::fd::AsFd::as_fd(
                &exit,
            ))];
            let _ = crate::poll::wait(&mut fds, Some(grace));
        }
        child.try_wait().ok().flatten()
    }

    pub fn read_as_user(
        path: &std::path::Path,
        user: &crate::session::User,
        max: u64,
        stuck: &mut StuckReads,
    ) -> std::io::Result<Vec<u8>> {
        read_as_user_within(path, user, max, stuck, READ_AS_USER_DEADLINE)
    }

    /// Runs a root-owned `cat` as the user (uid, gid, and groups) and takes
    /// at most `max` bytes of its output before `deadline`. The caller never
    /// touches the path: a FIFO, a stalled NFS or FUSE server, or a symbolic
    /// link swapped mid-lookup can only stall the child, which is killed.
    pub(crate) fn read_as_user_within(
        path: &std::path::Path,
        user: &crate::session::User,
        max: u64,
        stuck: &mut StuckReads,
        deadline: std::time::Duration,
    ) -> std::io::Result<Vec<u8>> {
        use super::ffi;
        use std::io::{Error, ErrorKind, Read};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        if !path.is_absolute() {
            // The child runs in `/`, so a relative path would name a
            // different file than the caller meant.
            return Err(Error::new(ErrorKind::InvalidInput, "path is not absolute"));
        }
        let cat = ["/usr/bin/cat", "/bin/cat"]
            .into_iter()
            .find(|cat| std::fs::metadata(cat).is_ok_and(|meta| is_root_owned_and_protected(&meta)))
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "no root-owned cat"))?;
        stuck.reap();
        if stuck.len() >= MAX_STUCK_READS {
            return Err(Error::new(
                ErrorKind::ResourceBusy,
                "too many reads are stuck",
            ));
        }
        let (uid, gid, groups) = (user.uid, user.gid, user.groups.clone());
        let same_groups = ffi::getgroups()? == groups;
        let mut command = Command::new(cat);
        command
            .arg("--")
            .arg(path)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: only direct system calls run between fork and exec.
        unsafe {
            command.pre_exec(move || {
                super::process::reset_signal_mask();
                super::process::inherit_none_from(3);
                if !same_groups {
                    ffi::setgroups(&groups)?;
                }
                ffi::setresgid(gid)?;
                ffi::setresuid(uid)?;
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let mut output = child.stdout.take().ok_or(ErrorKind::BrokenPipe)?;
        let end = std::time::Instant::now() + deadline;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        let result = loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break Err(Error::new(ErrorKind::TimedOut, "reading took too long"));
            }
            let mut fds = [crate::poll::PollFd::readable(std::os::fd::AsFd::as_fd(
                &output,
            ))];
            match crate::poll::wait(&mut fds, Some(left)) {
                Ok(0) => continue,
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => break Err(error),
            }
            match output.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(n) if (bytes.len() + n) as u64 > max => {
                    break Err(Error::new(ErrorKind::FileTooLarge, "file too large"));
                }
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        drop(output);
        if result.is_err() {
            let _ = child.kill();
        }
        // A read the FUSE server took and never answers ignores even
        // SIGKILL (and closing the file can wait on the server too), so
        // never wait on the child unbounded: give it a moment, then leave
        // it for a later call to reap.
        let status = reap_within(&mut child, READ_AS_USER_REAP_GRACE);
        let Some(status) = status else {
            stuck.abandon(child);
            return Err(Error::new(ErrorKind::TimedOut, "the read did not end"));
        };
        result?;
        if !status.success() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "the user cannot read it",
            ));
        }
        Ok(bytes)
    }

    pub fn root_owned_file(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        use std::io::{Error, ErrorKind};
        use std::os::unix::fs::MetadataExt;
        let refuse = |at: &std::path::Path, why: &str| {
            Error::new(
                ErrorKind::PermissionDenied,
                format!("{}: {why}", at.display()),
            )
        };
        let secure = |meta: &std::fs::Metadata, at: &std::path::Path| {
            if meta.uid() != 0 {
                Err(refuse(at, "not owned by root"))
            } else if meta.mode() & 0o022 != 0 {
                Err(refuse(at, "writable by group or others"))
            } else {
                Ok(())
            }
        };
        if !path.is_absolute() {
            return Err(Error::new(ErrorKind::InvalidInput, "path is not absolute"));
        }
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(refuse(path, "is a symbolic link"));
        }
        let resolved = std::fs::canonicalize(path)?;
        let meta = std::fs::metadata(&resolved)?;
        if !meta.is_file() {
            return Err(refuse(&resolved, "not a regular file"));
        }
        secure(&meta, &resolved)?;
        // Every directory resolution passes through: on the resolved path,
        // and on the path as given (a symbolic link in a directory the user
        // can write could be swapped after this check).
        for dir in resolved.ancestors().skip(1).chain(path.ancestors().skip(1)) {
            secure(&std::fs::metadata(dir)?, dir)?;
        }
        Ok(resolved)
    }

    pub fn open_untrusted_file(path: &std::path::Path, max: u64) -> std::io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK: opening a FIFO or a device must not wait for a peer.
        // O_NOFOLLOW: the last component may not be a symbolic link.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(super::ffi::O_NONBLOCK | super::ffi::O_NOFOLLOW | super::ffi::O_NOCTTY)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        if metadata.len() > max {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "file too large",
            ));
        }
        Ok(file)
    }

    pub fn fd_path(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<std::path::PathBuf> {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
    }

    pub fn statvfs(path: &std::path::Path) -> std::io::Result<crate::fs::FsSpace> {
        use super::ffi;
        use std::ffi::CString;
        let c_path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let mut raw = std::mem::MaybeUninit::<ffi::Statfs>::zeroed();
        // SAFETY: `c_path` is a valid NUL-terminated string and `raw` points to
        // writable storage sized for kernel x86_64 `struct statfs`.
        unsafe { ffi::statfs(c_path.as_ptr(), raw.as_mut_ptr()) }?;
        // SAFETY: `statfs` succeeded, initializing `raw`.
        let raw = unsafe { raw.assume_init() };
        let unit = if raw.f_frsize > 0 {
            raw.f_frsize as u64
        } else {
            raw.f_bsize.max(0) as u64
        };
        Ok(crate::fs::FsSpace {
            total_bytes: raw.f_blocks.saturating_mul(unit),
            available_bytes: raw.f_bavail.saturating_mul(unit),
            free_bytes: raw.f_bfree.saturating_mul(unit),
        })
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
            // fresh shared region.
            let address = unsafe {
                ffi::mmap(
                    std::ptr::null_mut(),
                    length,
                    ffi::PROT_READ | ffi::PROT_WRITE,
                    ffi::MAP_SHARED,
                    fd.as_raw_fd(),
                    offset,
                )
            }?;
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

        /// The mapping as 32-bit pixels; a trailing partial pixel is left out.
        pub fn pixels_mut(&mut self) -> &mut [u32] {
            // SAFETY: mappings start on a page boundary, so the address is
            // aligned for u32; every bit pattern is a valid u32; the length
            // is rounded down to whole pixels; `&mut self` makes it unique.
            unsafe { std::slice::from_raw_parts_mut(self.address.cast::<u32>(), self.length / 4) }
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: address/length describe a mapping created by `new`.
            let _ = unsafe { ffi::munmap(self.address, self.length) };
        }
    }

    fn kernel_page_size() -> usize {
        const AT_PAGESZ: usize = 6;
        if let Ok(bytes) = std::fs::read("/proc/self/auxv") {
            const WORD: usize = std::mem::size_of::<usize>();
            let (words, _) = bytes.as_chunks::<WORD>();
            let (entries, _) = words.as_chunks::<2>();
            for [key, val] in entries {
                let key = usize::from_ne_bytes(*key);
                let val = usize::from_ne_bytes(*val);
                if key == AT_PAGESZ && val.is_power_of_two() {
                    return val;
                }
                if key == 0 {
                    break;
                }
            }
        }
        4096
    }

    /// Zeroes `pixels`. Whole pages of a shared memory mapping are given
    /// back to the system (`MADV_REMOVE`) instead of written, so a cleared
    /// transparent area holds no memory; anything else is written.
    pub fn zero_pixels(pixels: &mut [u32]) {
        // madvise rounds the length up to whole pages, so the range must be
        // aligned to the kernel's real page size, not an assumed constant.
        static PAGE_SIZE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let page = *PAGE_SIZE.get_or_init(kernel_page_size);
        let start = pixels.as_mut_ptr() as usize;
        let end = start + std::mem::size_of_val(pixels);
        let first = start.next_multiple_of(page);
        let last = end / page * page;
        if last > first {
            // SAFETY: [first, last) lies inside `pixels`, which the caller
            // borrows uniquely; MADV_REMOVE only makes those pages read as
            // zero. On any other mapping it fails and nothing changes.
            let released =
                unsafe { ffi::madvise(first as *mut u8, last - first, ffi::MADV_REMOVE) }.is_ok();
            if released {
                let head = (first - start) / 4;
                let tail = (last - start) / 4;
                pixels[..head].fill(0);
                pixels[tail..].fill(0);
                return;
            }
        }
        pixels.fill(0);
    }

    /// Rows read per call, two buffers each.
    const ROWS_PER_READ: usize = 64;
    /// Between rows, bytes up to this many are read and thrown away: cheaper
    /// than another call.
    const MAX_ROW_GAP: usize = 4096;

    pub fn read_pixel_rows(
        file: &File,
        offset: u64,
        stride: usize,
        pixels: &mut [u32],
        width: usize,
        columns: usize,
    ) -> io::Result<()> {
        if pixels.is_empty() || columns == 0 || width == 0 {
            return Ok(());
        }
        let row_bytes = columns * 4;
        if columns > width || stride < row_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pixel rows wider than their stride",
            ));
        }
        let gap = stride - row_bytes;
        let mut rest = pixels;
        let mut offset = offset;
        let mut discarded = [0u8; MAX_ROW_GAP];
        let batch = match gap {
            0 if columns == width => usize::MAX,
            0..=MAX_ROW_GAP => ROWS_PER_READ,
            _ => 1,
        };
        while !rest.is_empty() {
            let rows = rest.len().div_ceil(width).min(batch);
            let (now, later) = rest.split_at_mut(rest.len().min(rows.saturating_mul(width)));
            if batch == usize::MAX {
                read_exact(file, now, offset)?;
                return Ok(());
            }
            let mut buffers = [const {
                ffi::Iovec {
                    base: std::ptr::null_mut(),
                    len: 0,
                }
            }; 2 * ROWS_PER_READ];
            let mut count = 0;
            for row in now.chunks_mut(width) {
                let row = row.get_mut(..columns).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "last pixel row is cut short")
                })?;
                buffers[count].base = row.as_mut_ptr().cast();
                buffers[count].len = row_bytes;
                buffers[count + 1].base = discarded.as_mut_ptr().cast();
                buffers[count + 1].len = gap.min(MAX_ROW_GAP);
                count += 2;
            }
            // Nothing need follow the last row in the file.
            let buffers = &buffers[..count - 1];
            let wanted: usize = buffers.iter().map(|buffer| buffer.len).sum();
            // SAFETY: every buffer is a row of `now` or `discarded`, both
            // borrowed uniquely here; any bytes are valid pixels.
            let read = unsafe { ffi::preadv(file.as_raw_fd(), buffers, offset) };
            if !matches!(read, Ok(read) if read == wanted) {
                // Interrupted, or the file is shorter: row by row, which
                // retries the one and reports the other.
                for (index, row) in now.chunks_mut(width).enumerate() {
                    read_exact(file, &mut row[..columns], offset + (index * stride) as u64)?;
                }
            }
            offset += (rows * stride) as u64;
            rest = later;
        }
        Ok(())
    }

    /// Fills `pixels` from `file` at `offset`.
    fn read_exact(file: &File, pixels: &mut [u32], offset: u64) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        // SAFETY: the same memory as bytes, borrowed uniquely through
        // `pixels`; every bit pattern is a valid u32.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                pixels.as_mut_ptr().cast::<u8>(),
                std::mem::size_of_val(pixels),
            )
        };
        file.read_exact_at(bytes, offset)
    }

    pub fn memfd(name: &str) -> io::Result<File> {
        let name = CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "memfd name contains NUL"))?;
        // SAFETY: name is a valid NUL-terminated string.
        let fd = unsafe { ffi::memfd_create(name.as_ptr(), ffi::MFD_CLOEXEC) }?;
        // SAFETY: successful memfd_create returns ownership of a new descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn sealable_memfd(name: &str) -> io::Result<File> {
        let name = CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "memfd name contains NUL"))?;
        // SAFETY: name is a valid NUL-terminated string.
        let fd =
            unsafe { ffi::memfd_create(name.as_ptr(), ffi::MFD_CLOEXEC | ffi::MFD_ALLOW_SEALING) }?;
        // SAFETY: successful memfd_create returns ownership of a new descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    const ALL_SEALS: i32 =
        ffi::F_SEAL_SHRINK | ffi::F_SEAL_GROW | ffi::F_SEAL_WRITE | ffi::F_SEAL_SEAL;

    pub fn seal(file: &File) -> io::Result<()> {
        // SAFETY: fcntl on a descriptor `file` keeps open; F_ADD_SEALS takes
        // an int argument.
        unsafe { ffi::fcntl(file.as_raw_fd(), ffi::F_ADD_SEALS, ALL_SEALS as usize) }?;
        Ok(())
    }

    pub fn is_sealed(file: &File) -> io::Result<bool> {
        // SAFETY: fcntl on a descriptor `file` keeps open; F_GET_SEALS
        // ignores its argument.
        match unsafe { ffi::fcntl(file.as_raw_fd(), ffi::F_GET_SEALS, 0) } {
            Ok(seals) => Ok(seals & ALL_SEALS == ALL_SEALS),
            // Not a sealable file (pipe, socket, regular file): not sealed.
            Err(error) if error.raw_os_error() == Some(ffi::EINVAL) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

pub mod pipe {
    use super::ffi;
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    use std::os::unix::net::UnixStream;

    pub enum PeerWriter {
        Pipe(File),
        Socket(UnixStream),
    }

    impl PeerWriter {
        pub fn new(fd: OwnedFd) -> Result<Self, OwnedFd> {
            let file = File::from(fd);
            let Ok(kind) = file.metadata().map(|metadata| metadata.file_type()) else {
                return Err(file.into());
            };
            if kind.is_socket() {
                return Ok(Self::Socket(OwnedFd::from(file).into()));
            }
            if !kind.is_fifo() {
                return Err(file.into());
            }
            // O_NONBLOCK belongs to the open file description, which the
            // peer shares and could change under us. Opening the pipe again
            // gives a description of our own.
            let own = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(ffi::O_NONBLOCK | ffi::O_CLOEXEC)
                .open(format!("/proc/self/fd/{}", file.as_raw_fd()));
            match own {
                Ok(own) => Ok(Self::Pipe(own)),
                Err(_) => Err(file.into()),
            }
        }

        pub fn write(&self, bytes: &[u8]) -> io::Result<usize> {
            match self {
                Self::Pipe(pipe) => (&*pipe).write(bytes),
                Self::Socket(socket) => super::net::send_nonblocking(socket, bytes),
            }
        }
    }

    impl AsFd for PeerWriter {
        fn as_fd(&self) -> BorrowedFd<'_> {
            match self {
                Self::Pipe(pipe) => pipe.as_fd(),
                Self::Socket(socket) => socket.as_fd(),
            }
        }
    }

    pub fn nonblocking_read_pipe() -> io::Result<(File, File)> {
        let mut descriptors = [-1; 2];
        // SAFETY: `descriptors` points to storage for both returned descriptors.
        unsafe { ffi::pipe2(descriptors.as_mut_ptr(), ffi::O_CLOEXEC) }?;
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

    pub fn set_capacity(pipe: BorrowedFd<'_>, bytes: usize) -> io::Result<()> {
        let bytes = i32::try_from(bytes).unwrap_or(i32::MAX) as usize;
        // SAFETY: F_SETPIPE_SZ takes only an integer argument on a live descriptor.
        unsafe { ffi::fcntl(pipe.as_raw_fd(), ffi::F_SETPIPE_SZ, bytes) }?;
        Ok(())
    }

    pub(super) fn set_nonblocking(fd: i32) -> io::Result<()> {
        // SAFETY: F_GETFL/F_SETFL take only integer arguments on a live descriptor.
        let flags = unsafe { ffi::fcntl(fd, ffi::F_GETFL, 0) }?;
        // SAFETY: as above.
        unsafe { ffi::fcntl(fd, ffi::F_SETFL, (flags | ffi::O_NONBLOCK) as usize) }?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::poll::{PollFd, wait};
        use std::io::Read;
        use std::time::Duration;

        #[test]
        fn peer_writers_never_block_on_a_blocking_descriptor() {
            let (reader, writer) = nonblocking_read_pipe().unwrap();
            let (socket, peer) = UnixStream::pair().unwrap();
            (&peer).write_all(b"unread").unwrap();
            let ends: [(OwnedFd, &mut dyn Read); 2] =
                [(writer.into(), &mut &reader), (socket.into(), &mut &peer)];
            for (fd, reader) in ends {
                let writer = PeerWriter::new(fd).ok().unwrap();
                let bytes = [1u8; 4096];
                let error = loop {
                    match writer.write(&bytes) {
                        Ok(_) => {}
                        Err(error) => break error,
                    }
                };
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                // Not ready while full, not even with unread input.
                let mut fds = [PollFd::writable(writer.as_fd())];
                assert_eq!(wait(&mut fds, Some(Duration::ZERO)).unwrap(), 0);
                let mut sink = vec![0; 1 << 20];
                let _ = reader.read(&mut sink).unwrap();
                assert_eq!(wait(&mut fds, Some(Duration::ZERO)).unwrap(), 1);
            }
            assert!(PeerWriter::new(File::open("/dev/null").unwrap().into()).is_err());
        }
    }
}

pub mod random {
    use super::ffi;
    use std::io;

    pub fn fill(bytes: &mut [u8]) -> io::Result<()> {
        let mut filled = 0;
        while filled < bytes.len() {
            let rest = &mut bytes[filled..];
            // SAFETY: `rest` is valid, writable storage of `rest.len()` bytes.
            match unsafe { ffi::getrandom(rest.as_mut_ptr(), rest.len(), 0) } {
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

pub mod process {
    use super::ffi;
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    /// Original pre-pinning CPU affinity mask saved before restricting Crystal
    /// processes to efficiency cores, so child processes launched for the user
    /// can restore full P+E core access in an async-signal-safe `pre_exec`.
    static ORIGINAL_AFFINITY_SAVED: AtomicBool = AtomicBool::new(false);
    static ORIGINAL_AFFINITY: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
    /// The soft `RLIMIT_NOFILE` before [`raise_open_file_limit`] raised it,
    /// plus one (0: not raised), restored in children before `exec`.
    pub(super) static ORIGINAL_NOFILE: AtomicU64 = AtomicU64::new(0);

    /// Clears the calling thread's blocked signal mask in a freshly forked
    /// child before `exec`, so children never inherit [`super::signal::SignalStream`]'s
    /// blocked signals (`SIGTERM`, `SIGINT`, `SIGHUP`, `SIGUSR1`, `SIGUSR2`).
    pub(super) unsafe fn reset_signal_mask() {
        let empty = 0u64;
        // SAFETY: `empty` is an 8-byte kernel sigset; `rt_sigprocmask` is a direct syscall.
        let _ = unsafe { ffi::rt_sigprocmask(ffi::SIG_SETMASK, &empty, std::ptr::null_mut()) };
    }

    /// Restores the process's pre-pinning CPU affinity mask in a freshly forked
    /// child before `exec`, so user applications and terminal shells are never
    /// trapped on efficiency cores. Async-signal-safe (atomic loads + syscall).
    pub(super) unsafe fn reset_cpu_affinity() {
        if !ORIGINAL_AFFINITY_SAVED.load(Ordering::Acquire) {
            return;
        }
        let mut mask = ffi::CpuSet::empty();
        for (dst, src) in mask.bits.iter_mut().zip(&ORIGINAL_AFFINITY) {
            *dst = src.load(Ordering::Relaxed);
        }
        if !mask.is_empty() {
            // SAFETY: `mask` is a valid `cpu_set_t` for pid 0 (the calling child).
            unsafe {
                let _ = ffi::sched_setaffinity(0, std::mem::size_of::<ffi::CpuSet>(), &mask);
            }
        }
    }

    /// Parses a Linux sysfs CPU list such as `"4-11"` or `"0,2,4-7"`.
    pub(super) fn parse_cpu_list(text: &str) -> Vec<usize> {
        let mut cpus = Vec::new();
        for part in text.trim().split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some((start, end)) = part.split_once('-') {
                let Ok(start) = start.trim().parse::<usize>() else {
                    continue;
                };
                let Ok(end) = end.trim().parse::<usize>() else {
                    continue;
                };
                if start <= end && end < ffi::CpuSet::max_cpus() {
                    cpus.extend(start..=end);
                }
            } else if let Ok(cpu) = part.parse::<usize>()
                && cpu < ffi::CpuSet::max_cpus()
            {
                cpus.push(cpu);
            }
        }
        cpus.sort_unstable();
        cpus.dedup();
        cpus
    }

    /// Picks efficiency CPUs from `(cpu_id, capacity)` pairs on heterogeneous
    /// systems (e.g. ARM big.LITTLE) where capacity differs across cores.
    pub(super) fn efficiency_cpus_from_capacities(pairs: &[(usize, u32)]) -> Vec<usize> {
        let Some(max_cap) = pairs.iter().map(|&(_, cap)| cap).max() else {
            return Vec::new();
        };
        let Some(min_cap) = pairs.iter().map(|&(_, cap)| cap).min() else {
            return Vec::new();
        };
        if min_cap >= max_cap {
            return Vec::new();
        }
        let mut cpus: Vec<usize> = pairs
            .iter()
            .filter_map(|&(cpu, cap)| {
                (cap < max_cap && cpu < ffi::CpuSet::max_cpus()).then_some(cpu)
            })
            .collect();
        cpus.sort_unstable();
        cpus.dedup();
        cpus
    }

    fn detect_efficiency_cores_in(sys_devices: &Path) -> Vec<usize> {
        // Intel hybrid CPUs (12th Gen+ Alder/Raptor/Meteor/Arrow/Lunar Lake):
        // `cpu_atom/cpus` lists E-cores and `cpu_core/cpus` lists P-cores.
        let atom_path = sys_devices.join("cpu_atom/cpus");
        let core_path = sys_devices.join("cpu_core/cpus");
        if core_path.exists()
            && let Ok(atom_text) = std::fs::read_to_string(&atom_path)
        {
            let cpus = parse_cpu_list(&atom_text);
            if !cpus.is_empty() {
                return cpus;
            }
        }
        // Asymmetric / ARM big.LITTLE fallback via per-CPU capacity.
        let cpu_dir = sys_devices.join("system/cpu");
        let Ok(entries) = std::fs::read_dir(&cpu_dir) else {
            return Vec::new();
        };
        let mut capacities = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(rest) = name.to_str().and_then(|s| s.strip_prefix("cpu")) else {
                continue;
            };
            let Ok(cpu) = rest.parse::<usize>() else {
                continue;
            };
            if let Ok(text) = std::fs::read_to_string(entry.path().join("cpu_capacity"))
                && let Ok(cap) = text.trim().parse::<u32>()
            {
                capacities.push((cpu, cap));
            }
        }
        efficiency_cpus_from_capacities(&capacities)
    }

    pub fn efficiency_core_count() -> usize {
        detect_efficiency_cores_in(Path::new("/sys/devices")).len()
    }

    pub fn prefer_efficiency_cores() -> io::Result<bool> {
        if std::env::var_os("CRYSTAL_NO_ECORE_PIN").is_some_and(|v| !v.is_empty() && v != "0") {
            return Ok(false);
        }
        let ecores = detect_efficiency_cores_in(Path::new("/sys/devices"));
        if ecores.is_empty() {
            return Ok(false);
        }
        let mut current = ffi::CpuSet::empty();
        // SAFETY: `current` is a valid `cpu_set_t` for pid 0 (calling thread).
        unsafe { ffi::sched_getaffinity(0, std::mem::size_of::<ffi::CpuSet>(), &mut current) }?;
        let mut desired = ffi::CpuSet::empty();
        for cpu in ecores {
            desired.set(cpu);
        }
        let target = current.intersect(&desired);
        if target.is_empty() || target == current {
            return Ok(false);
        }
        if !ORIGINAL_AFFINITY_SAVED.load(Ordering::Acquire) {
            for (dst, &src) in ORIGINAL_AFFINITY.iter().zip(&current.bits) {
                dst.store(src, Ordering::Relaxed);
            }
            ORIGINAL_AFFINITY_SAVED.store(true, Ordering::Release);
        }
        // SAFETY: `target` is a non-empty subset of the calling thread's allowed CPUs.
        unsafe { ffi::sched_setaffinity(0, std::mem::size_of::<ffi::CpuSet>(), &target) }?;
        Ok(true)
    }

    pub fn raise_open_file_limit() -> io::Result<u64> {
        let mut limit = ffi::Rlimit::default();
        // SAFETY: `limit` is a valid `rlimit64` to read into.
        unsafe { ffi::prlimit64(ffi::RLIMIT_NOFILE, std::ptr::null(), &mut limit) }?;
        if limit.cur >= limit.max {
            return Ok(limit.cur);
        }
        let raised = ffi::Rlimit {
            cur: limit.max,
            max: limit.max,
        };
        // SAFETY: `raised` is a valid `rlimit64`; the soft limit may rise to
        // the hard limit without privilege.
        unsafe { ffi::prlimit64(ffi::RLIMIT_NOFILE, &raised, std::ptr::null_mut()) }?;
        let _ = ORIGINAL_NOFILE.compare_exchange(
            0,
            limit.cur.saturating_add(1),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        Ok(raised.cur)
    }

    /// Marks every descriptor from `first` up close-on-exec in a freshly
    /// forked child, so one a library opened without `O_CLOEXEC` (Mesa,
    /// lavapipe, PAM, xkeyboard-config) never reaches the program. Marking
    /// instead of closing keeps the standard library's own exec-error pipe
    /// working. Best effort: kernels before 5.11 lack the flag.
    /// Async-signal-safe (one syscall).
    pub(super) unsafe fn inherit_none_from(first: RawFd) {
        // SAFETY: with `CLOSE_RANGE_CLOEXEC` no descriptor is closed.
        let _ = unsafe { ffi::close_range(first as u32, u32::MAX, ffi::CLOSE_RANGE_CLOEXEC) };
    }

    /// Restores the soft `RLIMIT_NOFILE` from before
    /// [`raise_open_file_limit`] in a freshly forked child before `exec`, so
    /// programs that still use `select` keep the limit they expect.
    /// Async-signal-safe (atomic load + syscalls).
    pub(super) unsafe fn reset_open_file_limit() {
        let saved = ORIGINAL_NOFILE.load(Ordering::Acquire);
        if saved == 0 {
            return;
        }
        let mut limit = ffi::Rlimit::default();
        // SAFETY: `limit` is a valid `rlimit64`; both calls are direct syscalls.
        unsafe {
            if ffi::prlimit64(ffi::RLIMIT_NOFILE, std::ptr::null(), &mut limit).is_ok() {
                limit.cur = (saved - 1).min(limit.max);
                let _ = ffi::prlimit64(ffi::RLIMIT_NOFILE, &limit, std::ptr::null_mut());
            }
        }
    }

    pub fn set_timer_slack(slack: Duration) -> io::Result<()> {
        let nanos = usize::try_from(slack.as_nanos())
            .unwrap_or(usize::MAX)
            .max(1);
        // SAFETY: PR_SET_TIMERSLACK takes one integer nanosecond argument.
        unsafe { ffi::prctl(ffi::PR_SET_TIMERSLACK, nanos, 0, 0, 0) }?;
        Ok(())
    }

    pub fn spawn(command: &mut Command) -> io::Result<Child> {
        // SAFETY: reset_signal_mask and reset_cpu_affinity only call
        // async-signal-safe functions and atomic loads.
        unsafe {
            command.pre_exec(|| {
                reset_signal_mask();
                reset_cpu_affinity();
                reset_open_file_limit();
                inherit_none_from(3);
                Ok(())
            });
        }
        command.spawn()
    }

    pub fn spawn_with_fd(
        command: &mut Command,
        fd: BorrowedFd<'_>,
        target: RawFd,
    ) -> io::Result<Child> {
        let source = fd.as_raw_fd();
        // SAFETY: the closure only calls async-signal-safe functions on a
        // descriptor that `fd` keeps open until `spawn` below returns.
        unsafe {
            command.pre_exec(move || {
                reset_signal_mask();
                reset_cpu_affinity();
                reset_open_file_limit();
                inherit_none_from(3);
                // SAFETY: source is live and target is private to the
                // not-yet-executed child process. dup2 onto itself is a
                // no-op that keeps close-on-exec, so clear it explicitly.
                if source == target {
                    ffi::fcntl(target, ffi::F_SETFD, 0).map(|_| ())
                } else {
                    ffi::dup2(source, target).map(|_| ())
                }
            });
        }
        command.spawn()
    }

    pub fn spawn_with_fds(command: &mut Command, fds: &[BorrowedFd<'_>]) -> io::Result<Child> {
        let sources = fds.iter().map(AsRawFd::as_raw_fd).collect::<Vec<_>>();
        let first = 3;
        let above = first + sources.len() as RawFd;
        // SAFETY: the closure only calls async-signal-safe functions on
        // descriptors that `fds` keeps open until `spawn` below returns.
        unsafe {
            command.pre_exec(move || {
                reset_signal_mask();
                reset_cpu_affinity();
                reset_open_file_limit();
                inherit_none_from(3);
                // Move every source above the targets first, so placing one
                // never overwrites another that is still to be placed.
                let mut moved = [0 as RawFd; 16];
                if sources.len() > moved.len() {
                    return Err(io::Error::from_raw_os_error(ffi::EINVAL));
                }
                for (slot, &source) in moved.iter_mut().zip(&sources) {
                    // SAFETY: `source` is live in the child.
                    *slot = ffi::fcntl(source, ffi::F_DUPFD_CLOEXEC, above as usize)?;
                }
                for (index, &source) in moved[..sources.len()].iter().enumerate() {
                    // SAFETY: `source` is a fresh duplicate; the target is
                    // private to the not-yet-executed child. dup2 leaves the
                    // new descriptor inheritable.
                    ffi::dup2(source, first + index as RawFd)?;
                }
                Ok(())
            });
        }
        command.spawn()
    }

    /// Writes `bytes` to the NUL-terminated `path`, async-signal-safely.
    ///
    /// # Safety
    ///
    /// For a freshly forked child: only raw syscalls, no allocation.
    unsafe fn write_proc_file(path: &[u8], bytes: &[u8]) -> io::Result<()> {
        // SAFETY: `path` is NUL-terminated and outlives the call.
        let fd = unsafe {
            ffi::openat(
                ffi::AT_FDCWD,
                path.as_ptr().cast(),
                ffi::O_WRONLY | ffi::O_CLOEXEC,
                0,
            )
        }?;
        // SAFETY: `fd` is open; `bytes` is a live slice.
        let written = unsafe { ffi::write(fd, bytes.as_ptr(), bytes.len()) };
        // SAFETY: `fd` was opened above and is closed once.
        let _ = unsafe { ffi::close(fd) };
        written.map(|_| ())
    }

    pub fn spawn_confined(
        command: &mut Command,
        limits: crate::process::Confinement,
    ) -> io::Result<Child> {
        // Formatted before the fork: the child may not allocate.
        let uid_map = format!("{0} {0} 1\n", ffi::getuid()).into_bytes();
        let gid_map = format!("{0} {0} 1\n", ffi::getgid()).into_bytes();
        let rlimits = [
            (ffi::RLIMIT_CORE, 0, 0),
            (ffi::RLIMIT_AS, limits.memory_bytes, limits.memory_bytes),
            (
                ffi::RLIMIT_CPU,
                limits.cpu_seconds,
                limits.cpu_seconds.saturating_add(1),
            ),
            (ffi::RLIMIT_FSIZE, limits.file_bytes, limits.file_bytes),
            (ffi::RLIMIT_NOFILE, limits.open_files, limits.open_files),
        ];
        // SAFETY: the closure only makes raw syscalls on memory captured
        // before the fork, and never allocates.
        unsafe {
            command.pre_exec(move || {
                reset_signal_mask();
                reset_cpu_affinity();
                inherit_none_from(3);
                // No controlling terminal, so the child cannot push input
                // into one (TIOCSTI).
                let _ = ffi::setsid();
                if limits.isolate {
                    ffi::prctl(ffi::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)?;
                    // Best effort: kernels may refuse unprivileged user
                    // namespaces. With one, the new network namespace has
                    // only a downed loopback. The maps are written before
                    // the limits: inherited descriptors stay open until
                    // exec, so under the open-file limit opening the map
                    // files could fail and leave the child unmapped.
                    if ffi::unshare(ffi::CLONE_NEWUSER | ffi::CLONE_NEWNET).is_ok() {
                        let _ = write_proc_file(b"/proc/self/uid_map\0", &uid_map);
                        let _ = write_proc_file(b"/proc/self/setgroups\0", b"deny");
                        let _ = write_proc_file(b"/proc/self/gid_map\0", &gid_map);
                    }
                }
                for &(resource, current, max) in &rlimits {
                    let limit = ffi::Rlimit { cur: current, max };
                    ffi::prlimit64(resource, &limit, std::ptr::null_mut())?;
                }
                Ok(())
            });
        }
        command.spawn()
    }

    pub fn user_id() -> u32 {
        ffi::getuid()
    }

    pub fn exit_notifier(child: &Child) -> io::Result<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor.
        let fd = unsafe { ffi::pidfd_open(child.id(), 0) }?;
        // SAFETY: a successful pidfd_open returns a uniquely owned descriptor.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }

    pub fn return_large_allocations() -> io::Result<()> {
        #[cfg(target_env = "gnu")]
        {
            // glibc raises its mmap and trim thresholds after the first large
            // free and creates up to 8×CPU 64 MiB arenas for worker threads.
            // Pinning these keeps freed buffers and per-thread arenas from
            // hoarding RSS across a multi-process desktop session.
            const M_TRIM_THRESHOLD: i32 = -1;
            const M_TOP_PAD: i32 = -2;
            const M_MMAP_THRESHOLD: i32 = -3;
            const M_ARENA_MAX: i32 = -8;
            // SAFETY: mallopt only adjusts allocator tunables; it is called
            // before the caller starts other threads.
            unsafe {
                let _ = ffi::mallopt(M_TRIM_THRESHOLD, 64 * 1024);
                let _ = ffi::mallopt(M_TOP_PAD, 32 * 1024);
                let _ = ffi::mallopt(M_ARENA_MAX, 2);
                if ffi::mallopt(M_MMAP_THRESHOLD, 128 * 1024) == 1 {
                    Ok(())
                } else {
                    Err(io::Error::other("mallopt(M_MMAP_THRESHOLD) failed"))
                }
            }
        }
        #[cfg(not(target_env = "gnu"))]
        {
            Ok(())
        }
    }

    pub fn trim_heap() {
        #[cfg(target_env = "gnu")]
        {
            // SAFETY: malloc_trim(0) is thread-safe in glibc and releases free
            // heap pages back to the OS.
            unsafe {
                let _ = ffi::malloc_trim(0);
            }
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
        // SAFETY: pid > 0 targets a single process with a standard POSIX signal number.
        unsafe { ffi::kill(pid, signal_number(signal)) }
    }

    fn signal_number(signal: crate::process::ProcessSignal) -> i32 {
        match signal {
            crate::process::ProcessSignal::Terminate => 15,
            crate::process::ProcessSignal::Kill => 9,
            crate::process::ProcessSignal::Stop => 19,
            crate::process::ProcessSignal::Continue => 18,
        }
    }

    pub fn signal_process_started(
        pid: u32,
        start_ticks: u64,
        signal: crate::process::ProcessSignal,
    ) -> io::Result<()> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let gone = || io::Error::new(io::ErrorKind::NotFound, "the process has exited");
        if pid == 0 || i32::try_from(pid).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pid out of range",
            ));
        }
        // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor.
        let pidfd = unsafe { ffi::pidfd_open(pid, 0) }.map_err(|error| {
            if error.raw_os_error() == Some(ffi::ESRCH) {
                gone()
            } else {
                error
            }
        })?;
        // SAFETY: a successful pidfd_open returns a uniquely owned descriptor.
        let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
        // The pidfd now names one process. If that process still has the
        // start time from the list, it is the one listed; a pid reused after
        // this point cannot change what the pidfd names.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| gone())?;
        let started = crate::system::parse_process_stat(&stat).map(|stat| stat.start_ticks);
        if started != Some(start_ticks) {
            return Err(gone());
        }
        // SAFETY: the pidfd is live; the signal is a standard number.
        unsafe { ffi::pidfd_send_signal(pidfd.as_raw_fd(), signal_number(signal)) }.map(|_| ())
    }

    /// Extracts the AppImage FUSE mount root (e.g. `/tmp/.mount_Foo123`) from
    /// an executable path inside it.
    fn extract_appimage_mount_dir(exe: &str) -> Option<&str> {
        let idx = exe.find("/.mount_")?;
        let end = exe[idx + 1..]
            .find('/')
            .map_or(exe.len(), |off| idx + 1 + off);
        (end > idx + "/.mount_".len()).then_some(&exe[..end])
    }

    fn unescape_mountinfo(field: &str) -> String {
        field.replace("\\040", " ").replace("\\011", "\t")
    }

    /// Reads `/proc/self/mountinfo` to find the mount source (typically the
    /// `.AppImage` filename) for `appdir`.
    fn mount_source_for_dir(appdir: &str) -> Option<String> {
        use std::io::Read;
        const MAX_MOUNTINFO: u64 = 512 * 1024;
        let file = std::fs::File::open("/proc/self/mountinfo").ok()?;
        let mut text = String::new();
        file.take(MAX_MOUNTINFO).read_to_string(&mut text).ok()?;
        for line in text.lines() {
            let Some((left, right)) = line.split_once(" - ") else {
                continue;
            };
            let Some(mount_point) = left.split_whitespace().nth(4) else {
                continue;
            };
            if unescape_mountinfo(mount_point) != appdir {
                continue;
            }
            if let Some(source) = right.split_whitespace().nth(1) {
                let source = unescape_mountinfo(source);
                if !source.is_empty() {
                    return Some(source);
                }
            }
        }
        None
    }

    /// Reads `APPIMAGE`, `APPDIR`, and `FLATPAK_ID` from `/proc/<pid>/environ`.
    fn read_proc_environ(pid: u32) -> (Option<String>, Option<String>, Option<String>) {
        use std::io::Read;
        const MAX_ENVIRON: u64 = 128 * 1024;
        let Ok(file) = std::fs::File::open(format!("/proc/{pid}/environ")) else {
            return (None, None, None);
        };
        let mut bytes = Vec::new();
        if file.take(MAX_ENVIRON).read_to_end(&mut bytes).is_err() {
            return (None, None, None);
        }
        let (mut appimage, mut appdir, mut flatpak_id) = (None, None, None);
        for entry in bytes.split(|&b| b == 0) {
            let Ok(text) = std::str::from_utf8(entry) else {
                continue;
            };
            let Some((key, value)) = text.split_once('=') else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() || value.contains('\0') {
                continue;
            }
            match key {
                "APPIMAGE"
                    if value.starts_with('/')
                        && std::fs::metadata(value).is_ok_and(|m| m.is_file()) =>
                {
                    appimage = Some(value.to_owned());
                }
                "APPDIR"
                    if value.starts_with('/')
                        && std::fs::metadata(value).is_ok_and(|m| m.is_dir()) =>
                {
                    appdir = Some(value.to_owned());
                }
                "FLATPAK_ID" if !value.contains('/') => {
                    flatpak_id = Some(value.to_owned());
                }
                _ => {}
            }
        }
        (appimage, appdir, flatpak_id)
    }

    /// Recovers the `.AppImage` file path for a mounted `appdir` when the
    /// Wayland client process (such as Electron/Chromium) zeroed its own
    /// `/proc/<pid>/environ`. Checks sibling/child processes for `APPDIR` +
    /// `APPIMAGE` first, then falls back to the AppImage FUSE helper's cmdline.
    fn find_appimage_for_mount(appdir: &str) -> Option<String> {
        use std::io::Read;
        const MAX_PROCS: usize = 4096;
        let mount_source = mount_source_for_dir(appdir);
        let mut fuse_fallback = None;
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return None;
        };
        for entry in entries.flatten().take(MAX_PROCS) {
            let Some(other_pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let (other_ai, other_dir, _) = read_proc_environ(other_pid);
            if other_dir.as_deref() == Some(appdir)
                && let Some(ai) = other_ai
            {
                return Some(ai);
            }
            if fuse_fallback.is_none()
                && let Some(ref expected_name) = mount_source
                && let Ok(file) = std::fs::File::open(format!("/proc/{other_pid}/cmdline"))
            {
                let mut cmd = Vec::new();
                if file.take(4096).read_to_end(&mut cmd).is_ok()
                    && let Some(arg0) = cmd
                        .split(|&b| b == 0)
                        .next()
                        .and_then(|s| std::str::from_utf8(s).ok())
                    && arg0.starts_with('/')
                    && !arg0.contains("/.mount_")
                    && std::path::Path::new(arg0)
                        .file_name()
                        .and_then(|n| n.to_str())
                        == Some(expected_name.as_str())
                    && std::fs::metadata(arg0).is_ok_and(|m| m.is_file())
                {
                    fuse_fallback = Some(arg0.to_owned());
                }
            }
        }
        fuse_fallback
    }

    pub fn parent_pid(pid: u32) -> Option<u32> {
        if pid == 0 {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ppid = crate::system::parse_process_stat(&stat)?.ppid;
        (ppid != 0).then_some(ppid)
    }

    pub fn name(pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let comm = comm.trim_end_matches('\n');
        (!comm.is_empty()).then(|| comm.to_owned())
    }

    pub fn launch_origin(pid: u32) -> crate::process::ProcessOrigin {
        let mut origin = crate::process::ProcessOrigin::default();
        if pid == 0 {
            return origin;
        }
        let (appimage, appdir, flatpak_id) = read_proc_environ(pid);
        origin.appimage = appimage;
        origin.appdir = appdir;
        origin.flatpak_id = flatpak_id;
        if let Ok(target) = std::fs::read_link(format!("/proc/{pid}/exe"))
            && let Some(exe) = target.to_str()
            && exe.starts_with('/')
            && !exe.ends_with(" (deleted)")
        {
            if let Some(mount_dir) = extract_appimage_mount_dir(exe) {
                if origin.appdir.is_none() && std::fs::metadata(mount_dir).is_ok_and(|m| m.is_dir())
                {
                    origin.appdir = Some(mount_dir.to_owned());
                }
            } else if std::fs::metadata(exe).is_ok_and(|m| m.is_file()) {
                origin.executable = Some(exe.to_owned());
            }
        }
        if origin.appimage.is_none()
            && let Some(ref appdir) = origin.appdir
        {
            origin.appimage = find_appimage_for_mount(appdir);
        }
        origin
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn extracts_appimage_mount_root_from_exe_path() {
            assert_eq!(
                extract_appimage_mount_dir("/tmp/.mount_T3-CodPfdghE/t3code"),
                Some("/tmp/.mount_T3-CodPfdghE")
            );
            assert_eq!(
                extract_appimage_mount_dir("/tmp/.mount_Obsidi123/usr/bin/obsidian"),
                Some("/tmp/.mount_Obsidi123")
            );
            assert_eq!(extract_appimage_mount_dir("/usr/bin/firefox"), None);
            assert_eq!(
                unescape_mountinfo("/tmp/.mount_My\\040App/foo"),
                "/tmp/.mount_My App/foo"
            );
        }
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
            slot.events = if entry.readable { ffi::POLLIN } else { 0 }
                | if entry.writable { ffi::POLLOUT } else { 0 }
                | if entry.priority { ffi::POLLPRI } else { 0 };
        }
        // Round up so a sub-millisecond deadline sleeps instead of spinning.
        let milliseconds = timeout.map_or(-1, |timeout| {
            i32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        });
        // SAFETY: raw holds fds.len() initialized pollfd entries.
        let ready = match unsafe { ffi::poll(raw.as_mut_ptr(), fds.len(), milliseconds) } {
            Ok(ready) => ready,
            Err(error) => {
                for entry in fds.iter_mut() {
                    entry.ready = false;
                }
                return if error.kind() == io::ErrorKind::Interrupted {
                    Ok(0)
                } else {
                    Err(error)
                };
            }
        };
        for (slot, entry) in raw.iter().zip(fds.iter_mut()) {
            entry.ready = slot.revents & (slot.events | ffi::POLLERR | ffi::POLLHUP) != 0;
        }
        Ok(ready)
    }

    /// Nonblocking eventfd counter.
    pub struct Waker {
        file: File,
    }

    impl Waker {
        pub fn new() -> io::Result<Self> {
            // SAFETY: eventfd2 has no pointer arguments and returns a new fd.
            let fd = unsafe { ffi::eventfd2(0, ffi::EFD_NONBLOCK | ffi::EFD_CLOEXEC) }?;
            Ok(Self {
                // SAFETY: fd is uniquely owned after a successful eventfd2 call.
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
            let mut mask = 0u64;
            for signal in signals {
                mask |= 1u64 << (number(*signal) - 1);
            }
            // SAFETY: `mask` is an 8-byte kernel sigset; a null old-mask pointer is allowed.
            unsafe { ffi::rt_sigprocmask(ffi::SIG_BLOCK, &mask, std::ptr::null_mut()) }?;
            // SAFETY: -1 requests a new signalfd for the initialized mask.
            let fd = unsafe { ffi::signalfd4(-1, &mask, ffi::SFD_NONBLOCK | ffi::SFD_CLOEXEC) }?;
            Ok(Self {
                // SAFETY: fd is uniquely owned after a successful signalfd4 call.
                file: unsafe { File::from_raw_fd(fd) },
            })
        }

        pub fn read(&mut self) -> io::Result<Option<Signal>> {
            // `signalfd_siginfo` is 128 bytes; `ssi_signo` is the first field.
            let mut info = [0u8; 128];
            loop {
                match self.file.read(&mut info) {
                    Ok(128) => {
                        let signo = i32::from_ne_bytes([info[0], info[1], info[2], info[3]]);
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
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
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
        pub fn empty() -> io::Result<Self> {
            // SAFETY: inotify_init1 has no pointer arguments and returns a new fd.
            let fd = unsafe { ffi::inotify_init1(ffi::O_NONBLOCK | ffi::O_CLOEXEC) }?;
            // SAFETY: fd is uniquely owned after successful inotify_init1.
            let file = unsafe { File::from_raw_fd(fd) };
            Ok(Self { file })
        }

        pub fn add(&self, directory: &Path) -> io::Result<()> {
            let directory = CString::new(directory.as_os_str().as_encoded_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
            let mask = ffi::IN_CLOSE_WRITE
                | ffi::IN_MOVED_TO
                | ffi::IN_CREATE
                | ffi::IN_DELETE
                | ffi::IN_DELETE_SELF
                | ffi::IN_MOVE_SELF
                | ffi::IN_MOVED_FROM
                | ffi::IN_ATTRIB;
            use std::os::fd::AsRawFd;
            // SAFETY: fd is live and directory is a valid NUL-terminated pathname.
            unsafe { ffi::inotify_add_watch(self.file.as_raw_fd(), directory.as_ptr(), mask) }?;
            Ok(())
        }

        pub fn new(directory: &Path) -> io::Result<Self> {
            let watcher = Self::empty()?;
            watcher.add(directory)?;
            Ok(watcher)
        }

        /// Drains pending events and reports whether any arrived.
        pub fn changed(&mut self) -> io::Result<bool> {
            let mut buffer = [0u8; 4096];
            let mut any = false;
            loop {
                match self.file.read(&mut buffer) {
                    Ok(0) => return Ok(any),
                    Ok(_) => any = true,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(any),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
        }

        /// Drains pending events and reports whether any named `name`, or
        /// concerned the directory itself (or overflowed the queue), so a
        /// change to another file in the directory is not reported.
        pub fn changed_named(&mut self, name: &std::ffi::OsStr) -> io::Result<bool> {
            let name = name.as_encoded_bytes();
            let mut buffer = [0u8; 4096];
            let mut any = false;
            loop {
                let read = match self.file.read(&mut buffer) {
                    Ok(0) => return Ok(any),
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(any),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                };
                any |= events_name(&buffer[..read], name);
            }
        }
    }

    /// Whether the `struct inotify_event` records in `events` include one
    /// for `name`, for the directory itself, or a queue overflow.
    fn events_name(mut events: &[u8], name: &[u8]) -> bool {
        const HEADER: usize = 16;
        let mut found = false;
        while events.len() >= HEADER {
            let field = |at: usize| {
                u32::from_ne_bytes([events[at], events[at + 1], events[at + 2], events[at + 3]])
            };
            let (mask, len) = (field(4), field(12) as usize);
            let Some(raw) = events.get(HEADER..HEADER + len) else {
                return true;
            };
            let event_name = raw.split(|&byte| byte == 0).next().unwrap_or_default();
            found |= mask & ffi::IN_Q_OVERFLOW != 0 || len == 0 || event_name == name;
            events = &events[HEADER + len..];
        }
        found
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn events_name_matches_only_the_named_file() {
            let event = |mask: u32, name: &[u8]| {
                let len = name.len().div_ceil(16) * 16;
                let mut bytes = Vec::new();
                for field in [1, mask, 0, len as u32] {
                    bytes.extend_from_slice(&field.to_ne_bytes());
                }
                bytes.extend_from_slice(name);
                bytes.resize(16 + len, 0);
                bytes
            };
            let other = event(super::ffi::IN_CLOSE_WRITE, b"beryl.json");
            let config = event(super::ffi::IN_MOVED_TO, b"config.json");
            assert!(!super::events_name(&other, b"config.json"));
            assert!(super::events_name(
                &[other.clone(), config].concat(),
                b"config.json"
            ));
            assert!(super::events_name(
                &event(super::ffi::IN_DELETE_SELF, b""),
                b"config.json"
            ));
            assert!(super::events_name(
                &event(super::ffi::IN_Q_OVERFLOW, b""),
                b"config.json"
            ));
            assert!(!super::events_name(
                &event(0, b"config.json.bak"),
                b"config.json"
            ));
        }
    }
}

pub mod uevent {
    use super::ffi;
    use crate::uevent::Uevent;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::fd::FromRawFd;

    /// Nonblocking `NETLINK_KOBJECT_UEVENT` socket subscribed to either the
    /// kernel's raw uevent broadcast group (group 1) or udev's filtered group
    /// (group 2, with an in-kernel BPF filter for one subsystem).
    pub struct UeventSocket {
        file: File,
        subsystem: Option<String>,
    }

    impl std::os::fd::AsFd for UeventSocket {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.file.as_fd()
        }
    }

    /// MurmurHash2 (seed 0) matching systemd/libudev's `util_string_hash32`
    /// stored in `udev_monitor_netlink_header.filter_subsystem_hash`.
    fn udev_string_hash32(bytes: &[u8]) -> u32 {
        const M: u32 = 0x5bd1_e995;
        let mut h = bytes.len() as u32;
        let mut chunks = bytes.chunks_exact(4);
        for chunk in chunks.by_ref() {
            let mut k = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            k = k.wrapping_mul(M);
            k ^= k >> 24;
            k = k.wrapping_mul(M);
            h = h.wrapping_mul(M);
            h ^= k;
        }
        let rem = chunks.remainder();
        if rem.len() == 3 {
            h ^= u32::from(rem[2]) << 16;
        }
        if rem.len() >= 2 {
            h ^= u32::from(rem[1]) << 8;
        }
        if !rem.is_empty() {
            h ^= u32::from(rem[0]);
            h = h.wrapping_mul(M);
        }
        h ^= h >> 13;
        h = h.wrapping_mul(M);
        h ^= h >> 15;
        h
    }

    /// Classic BPF filter accepting only `libudev` netlink datagrams whose
    /// `filter_subsystem_hash` (offset 24, big-endian) matches `subsystem`.
    fn udev_subsystem_filter(subsystem: &str) -> [ffi::SockFilter; 8] {
        const LD_W_ABS: u16 = 0x20;
        const LD_W_LEN: u16 = 0x80;
        const JMP_JEQ_K: u16 = 0x15;
        const JMP_JGE_K: u16 = 0x35;
        const RET_K: u16 = 0x06;
        let hash = udev_string_hash32(subsystem.as_bytes());
        [
            // [0] A = len
            ffi::SockFilter {
                code: LD_W_LEN,
                jt: 0,
                jf: 0,
                k: 0,
            },
            // [1] if len >= 40 continue ([2]), else drop ([7])
            ffi::SockFilter {
                code: JMP_JGE_K,
                jt: 0,
                jf: 5,
                k: 40,
            },
            // [2] A = magic (big-endian u32 at offset 8)
            ffi::SockFilter {
                code: LD_W_ABS,
                jt: 0,
                jf: 0,
                k: 8,
            },
            // [3] if magic == 0xfeedcafe continue ([4]), else drop ([7])
            ffi::SockFilter {
                code: JMP_JEQ_K,
                jt: 0,
                jf: 3,
                k: 0xfeed_cafe,
            },
            // [4] A = filter_subsystem_hash (big-endian u32 at offset 24)
            ffi::SockFilter {
                code: LD_W_ABS,
                jt: 0,
                jf: 0,
                k: 24,
            },
            // [5] if hash == target accept ([6]), else drop ([7])
            ffi::SockFilter {
                code: JMP_JEQ_K,
                jt: 0,
                jf: 1,
                k: hash,
            },
            // [6] accept full packet
            ffi::SockFilter {
                code: RET_K,
                jt: 0,
                jf: 0,
                k: u32::MAX,
            },
            // [7] drop
            ffi::SockFilter {
                code: RET_K,
                jt: 0,
                jf: 0,
                k: 0,
            },
        ]
    }

    impl UeventSocket {
        pub fn open() -> io::Result<Self> {
            // SAFETY: socket has no pointer arguments and returns a new fd.
            let fd = unsafe {
                ffi::socket(
                    ffi::AF_NETLINK,
                    ffi::SOCK_DGRAM | ffi::SOCK_NONBLOCK | ffi::SOCK_CLOEXEC,
                    ffi::NETLINK_KOBJECT_UEVENT,
                )
            }?;
            // SAFETY: fd is uniquely owned after a successful socket call.
            let file = unsafe { File::from_raw_fd(fd) };
            let address = ffi::SockaddrNl {
                family: ffi::AF_NETLINK as u16,
                pad: 0,
                pid: 0,
                groups: 1,
            };
            // SAFETY: address is a live sockaddr_nl of the length passed.
            unsafe { ffi::bind(fd, &address, std::mem::size_of::<ffi::SockaddrNl>() as u32) }?;
            Ok(Self {
                file,
                subsystem: None,
            })
        }

        /// Opens a nonblocking udev uevent socket filtered in the kernel to
        /// `subsystem` (e.g. `"usb"`), so chatty unrelated subsystems such as
        /// `power_supply` never wake the caller.
        pub fn open_subsystem(subsystem: &str) -> io::Result<Self> {
            // SAFETY: socket has no pointer arguments and returns a new fd.
            let fd = unsafe {
                ffi::socket(
                    ffi::AF_NETLINK,
                    ffi::SOCK_DGRAM | ffi::SOCK_NONBLOCK | ffi::SOCK_CLOEXEC,
                    ffi::NETLINK_KOBJECT_UEVENT,
                )
            }?;
            // SAFETY: fd is uniquely owned after a successful socket call.
            let file = unsafe { File::from_raw_fd(fd) };
            let program = udev_subsystem_filter(subsystem);
            let filter = ffi::SockFprog {
                len: program.len() as u16,
                filter: program.as_ptr(),
            };
            // Attach the BPF filter before binding so no unfiltered packets
            // enter the receive queue.
            // SAFETY: `filter` points at `program`, which outlives the call.
            unsafe {
                ffi::setsockopt(
                    fd,
                    ffi::SOL_SOCKET,
                    ffi::SO_ATTACH_FILTER,
                    (&raw const filter).cast(),
                    std::mem::size_of_val(&filter) as u32,
                )
            }?;
            let address = ffi::SockaddrNl {
                family: ffi::AF_NETLINK as u16,
                pad: 0,
                pid: 0,
                groups: 2,
            };
            // SAFETY: address is a live sockaddr_nl of the length passed.
            unsafe { ffi::bind(fd, &address, std::mem::size_of::<ffi::SockaddrNl>() as u32) }?;
            Ok(Self {
                file,
                subsystem: Some(subsystem.to_owned()),
            })
        }

        /// Reads one pending uevent; `None` once the socket is drained.
        /// Malformed datagrams are skipped.
        pub fn read(&mut self) -> io::Result<Option<Uevent>> {
            let mut buffer = [0u8; 8192];
            loop {
                match self.file.read(&mut buffer) {
                    Ok(0) => return Ok(None),
                    Ok(length) => {
                        let parsed = if let Some(want) = &self.subsystem {
                            crate::uevent::parse_udev(&buffer[..length])
                                .filter(|event| event.subsystem == *want)
                        } else {
                            crate::uevent::parse(&buffer[..length])
                        };
                        if let Some(event) = parsed {
                            return Ok(Some(event));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    // The receive queue overflowed while nobody read it; the
                    // lost events are skipped and reading continues.
                    Err(error) if error.raw_os_error() == Some(ffi::ENOBUFS) => {}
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
        let _ = unsafe { ffi::clock_gettime(ffi::CLOCK_MONOTONIC, &mut now) };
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
        let mut now = ffi::Timespec {
            seconds: 0,
            nanoseconds: 0,
        };
        // SAFETY: clock_gettime writes one timespec to a valid pointer.
        unsafe { ffi::clock_gettime(ffi::CLOCK_REALTIME, &mut now) }.ok()?;
        let timestamp = now.seconds;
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
    fn inherited_streams_are_taken_once_and_only_if_sockets() {
        use std::io::Read as _;
        use std::os::fd::{AsRawFd, IntoRawFd};
        let (mine, theirs) = crate::net::UnixStream::pair().unwrap();
        let fd = theirs.into_raw_fd();
        let mut taken = crate::net::take_inherited_stream(fd).unwrap();
        assert_ne!(
            // SAFETY: F_GETFD reads descriptor flags.
            unsafe { ffi::fcntl(taken.as_raw_fd(), ffi::F_GETFD, 0) }.unwrap() & 1,
            0,
            "close-on-exec"
        );
        assert!(
            crate::net::take_inherited_stream(fd).is_err(),
            "taken twice"
        );
        (&mine).write_all(b"hi").unwrap();
        let mut bytes = [0; 2];
        taken.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"hi");

        let file = shm::memfd("not-a-socket").unwrap();
        assert!(crate::net::take_inherited_stream(file.as_raw_fd()).is_err());
        // A refused descriptor is left open.
        file.set_len(4).unwrap();
        assert!(crate::net::take_inherited_stream(1).is_err());
    }

    #[test]
    fn random_fill_differs_between_calls() {
        let (mut first, mut second) = ([0u8; 64], [0u8; 64]);
        crate::random::fill(&mut first).unwrap();
        crate::random::fill(&mut second).unwrap();
        assert_ne!(first, second);
        assert_ne!(first, [0; 64]);
    }

    #[test]
    fn mappings_read_as_pixels_and_secrets_are_wiped() {
        use fs::FileExt;
        use std::os::fd::AsFd;
        let file = shm::memfd("pixels").unwrap();
        file.set_len(4096).unwrap();
        let mut mapping = shm::Mapping::new(file.as_fd(), 4096, 0).unwrap();
        mapping.pixels_mut()[1] = 0x0403_0201;
        assert_eq!(mapping.pixels_mut().len(), 1024);
        assert_eq!(&mapping.bytes()[4..8], &0x0403_0201u32.to_ne_bytes());
        file.write_all_at(b"xy", 10).unwrap();
        assert_eq!(&mapping.bytes()[10..12], b"xy");
        mapping.bytes_mut()[0] = 7;
        let mut byte = [0u8];
        file.read_exact_at(&mut byte, 0).unwrap();
        assert_eq!(byte[0], 7);
        let mut secret = *b"hunter2";
        crate::secret::zeroize(&mut secret);
        assert_eq!(secret, [0; 7]);
    }

    #[test]
    fn zeroing_shared_pixels_releases_whole_pages() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        let length = 64 * 4096;
        let file = shm::memfd("zero-test").unwrap();
        file.set_len(length as u64).unwrap();
        let mut mapping = shm::Mapping::new(file.as_fd(), length, 0).unwrap();
        // SAFETY: the page-aligned mapping holds whole u32s.
        let (_, pixels, _) = unsafe { mapping.bytes_mut().align_to_mut::<u32>() };
        pixels.fill(0xffff_ffff);
        let written = file.metadata().unwrap().blocks();
        // Zero all but one pixel at each end: 62 whole pages are released.
        let end = pixels.len() - 1;
        shm::zero_pixels(&mut pixels[1..end]);
        // Measured before reading: reading a released page through a
        // shared mapping allocates it again.
        let released = written - file.metadata().unwrap().blocks();
        assert_eq!(released * 512, 62 * 4096);
        assert!(pixels[1..end].iter().all(|&pixel| pixel == 0));
        assert_eq!((pixels[0], pixels[end]), (0xffff_ffff, 0xffff_ffff));

        // Memory that is not a shared mapping is simply written.
        let mut heap = vec![7u32; 8192];
        shm::zero_pixels(&mut heap[3..]);
        assert!(heap[3..].iter().all(|&pixel| pixel == 0) && heap[2] == 7);
    }

    #[test]
    fn pixel_rows_are_read_around_any_gap() {
        use fs::FileExt;
        // A tight buffer, one with a small gap, and one with a gap too wide
        // to read through; more rows than one call takes.
        for (width, stride, columns) in [(20, 80, 20), (24, 100, 20), (20, 80, 13), (5, 9000, 5)] {
            let rows = 150;
            let file = shm::memfd("rows").unwrap();
            let bytes: Vec<u8> = (0..stride * rows)
                .map(|index| (index * 31 % 251) as u8)
                .collect();
            // The file ends with the last row's last pixel.
            let end = 8 + stride * (rows - 1) + columns * 4;
            file.write_all_at(&bytes[..end - 8], 8).unwrap();
            let mut pixels = vec![7u32; width * rows];
            shm::read_pixel_rows(&file, 8, stride, &mut pixels, width, columns).unwrap();
            for (y, row) in pixels.chunks(width).enumerate() {
                for (x, &pixel) in row.iter().enumerate() {
                    let at = y * stride + x * 4;
                    let expected = if x < columns {
                        u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap())
                    } else {
                        7
                    };
                    assert_eq!(pixel, expected, "stride {stride}, pixel {x},{y}");
                }
            }
            file.set_len(end as u64 - 1).unwrap();
            let short = shm::read_pixel_rows(&file, 8, stride, &mut pixels, width, columns);
            assert_eq!(short.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        }
        let file = shm::memfd("rows").unwrap();
        assert!(shm::read_pixel_rows(&file, 0, 16, &mut [0; 8], 8, 8).is_err());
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
    fn sealed_memfds_are_immutable_and_verified() {
        use fs::FileExt;
        let plain = shm::memfd("crystal-sys-unsealable").unwrap();
        assert!(!shm::is_sealed(&plain).unwrap());
        assert!(shm::seal(&plain).is_err());
        let (reader, _writer) = pipe::nonblocking_read_pipe().unwrap();
        assert!(!shm::is_sealed(&reader).unwrap());

        let file = shm::sealable_memfd("crystal-sys-seal").unwrap();
        assert!(!shm::is_sealed(&file).unwrap());
        file.write_all_at(b"snapshot", 0).unwrap();
        // Sealing fails while a writable shared mapping exists.
        {
            let _mapping = shm::Mapping::new(fd::AsFd::as_fd(&file), 8, 0).unwrap();
            assert!(shm::seal(&file).is_err());
        }
        shm::seal(&file).unwrap();
        assert!(shm::is_sealed(&file).unwrap());
        assert!(file.write_all_at(b"x", 0).is_err());
        assert!(file.set_len(4).is_err());
        assert!(file.set_len(64).is_err());
        assert!(shm::Mapping::new(fd::AsFd::as_fd(&file), 8, 0).is_err());

        let sealed = crate::shm::sealed_memfd("crystal-sys-sealed", b"abc").unwrap();
        assert_eq!(crate::shm::read_sealed(&sealed, 3, 16).unwrap(), b"abc");
        assert_eq!(crate::shm::read_sealed(&sealed, 2, 16).unwrap(), b"ab");
        assert!(crate::shm::read_sealed(&sealed, 4, 16).is_err());
        assert!(crate::shm::read_sealed(&sealed, 3, 2).is_err());
        assert!(crate::shm::read_sealed(&plain, 0, 16).is_err());
    }

    #[test]
    fn a11y_consumer_variables_name_descriptor_3_and_a_consumer() {
        use crate::net::a11y_consumer_env;
        assert_eq!(
            a11y_consumer_env(Some("3"), Some("agent")).unwrap(),
            (3, "agent".to_owned())
        );
        assert!(a11y_consumer_env(Some("3"), Some("screen_reader")).is_ok());
        for (fd, kind) in [
            (Some("4"), Some("agent")),
            (None, Some("agent")),
            (Some("3"), Some("shell")),
            (Some("3"), None),
            (Some(" 3"), Some("agent")),
        ] {
            assert!(a11y_consumer_env(fd, kind).is_err(), "{fd:?} {kind:?}");
        }
    }

    #[test]
    fn spawn_with_fd_keeps_a_descriptor_already_at_its_target() {
        use std::os::fd::AsRawFd;
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let raw = a.as_raw_fd();
        let mut command = std::process::Command::new("/bin/sh");
        command.arg("-c").arg(format!("[ -e /proc/self/fd/{raw} ]"));
        let status = process::spawn_with_fd(&mut command, fd::AsFd::as_fd(&a), raw)
            .unwrap()
            .wait()
            .unwrap();
        assert!(status.success(), "descriptor {raw} was closed at exec");
    }

    #[test]
    fn spawn_with_fds_places_descriptors_from_three_up() {
        let (a, _a) = std::os::unix::net::UnixStream::pair().unwrap();
        let (b, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut command = std::process::Command::new("/bin/sh");
        // Both are sockets, and nothing else is passed.
        command
            .arg("-c")
            .arg("[ -S /proc/self/fd/3 ] && [ -S /proc/self/fd/4 ] && ! [ -e /proc/self/fd/5 ]");
        let fds = [fd::AsFd::as_fd(&b), fd::AsFd::as_fd(&a)];
        let status = process::spawn_with_fds(&mut command, &fds)
            .unwrap()
            .wait()
            .unwrap();
        assert!(status.success(), "descriptors 3 and 4 were not passed");
    }

    #[test]
    fn signal_process_started_spares_a_different_process() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let started = crate::system::parse_process_stat(&stat)
            .unwrap()
            .start_ticks;
        assert_ne!(started, 0);
        // Another start time: as if the pid had been reused.
        let error =
            process::signal_process_started(pid, started + 1, crate::process::ProcessSignal::Kill)
                .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(
            child.try_wait().unwrap().is_none(),
            "the process was spared"
        );
        process::signal_process_started(pid, started, crate::process::ProcessSignal::Kill).unwrap();
        assert!(!child.wait().unwrap().success());
        // Reaped: the pid names nothing now.
        assert_eq!(
            process::signal_process_started(pid, started, crate::process::ProcessSignal::Kill)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn spawn_helpers_pass_no_leaked_inheritable_descriptor() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        // What a library opening a file without O_CLOEXEC leaves behind.
        // SAFETY: `a` is open; F_DUPFD returns a new, inheritable descriptor.
        let leaked = unsafe {
            ffi::fcntl(a.as_raw_fd(), 0 /* F_DUPFD */, 100)
        }
        .unwrap();
        // SAFETY: `leaked` was just created and is owned only here.
        let leaked = unsafe { OwnedFd::from_raw_fd(leaked) };
        let script = format!("! [ -e /proc/self/fd/{} ]", leaked.as_raw_fd());
        let run =
            |spawn: &dyn Fn(&mut std::process::Command) -> std::io::Result<std::process::Child>| {
                let mut command = std::process::Command::new("/bin/sh");
                command.arg("-c").arg(&script);
                spawn(&mut command).unwrap().wait().unwrap().success()
            };
        assert!(run(&|command| process::spawn(command)), "spawn");
        assert!(
            run(&|command| process::spawn_with_fd(command, fd::AsFd::as_fd(&a), 3)),
            "spawn_with_fd"
        );
        assert!(
            run(&|command| process::spawn_with_fds(command, &[fd::AsFd::as_fd(&a)])),
            "spawn_with_fds"
        );
        drop(leaked);
    }

    #[test]
    fn spawn_confined_applies_limits_and_keeps_the_uid() {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .env_clear()
            .arg("-c")
            .arg(
                "ulimit -c; ulimit -n; ulimit -f; grep NoNewPrivs /proc/self/status; id -u; \
                 readlink /proc/self/ns/net; grep -c : /proc/net/dev",
            )
            .stdout(std::process::Stdio::piped());
        let limits = crate::process::Confinement {
            memory_bytes: 1 << 30,
            cpu_seconds: 5,
            file_bytes: 1024 * 512,
            open_files: 32,
            isolate: true,
        };
        let output = crate::process::spawn_confined(&mut command, limits)
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[..3], ["0", "32", "1024"], "{text}");
        assert!(lines[3].ends_with('1'), "{text}");
        // Mapped to itself in the new user namespace, or left alone.
        assert_eq!(lines[4], process::user_id().to_string());
        // Where the kernel allows it, the child has only a loopback.
        let own = std::fs::read_link("/proc/self/ns/net").unwrap();
        if own.to_string_lossy() != lines[5] {
            assert_eq!(lines[6], "1", "{text}");
        }
    }

    #[test]
    fn root_owned_file_refuses_user_files_links_and_writable_directories() {
        use std::io::ErrorKind;
        let dir = std::env::temp_dir().join(format!("crystal-sys-owned-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tool");
        std::fs::write(&file, b"").unwrap();
        let link = dir.join("link");
        let _ = std::fs::remove_file(&link);
        let root_tool = ["/usr/bin/env", "/bin/sh"]
            .into_iter()
            .map(std::path::Path::new)
            .find(|path| path.exists())
            .unwrap();
        std::os::unix::fs::symlink(root_tool, &link).unwrap();
        if super::process::user_id() != 0 {
            assert_eq!(
                fs::root_owned_file(&file).unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
        }
        // A link to a root-owned file is refused: whoever owns the link's
        // directory could point it elsewhere.
        assert_eq!(
            fs::root_owned_file(&link).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        assert_eq!(
            fs::root_owned_file(&dir.join("missing"))
                .unwrap_err()
                .kind(),
            ErrorKind::NotFound
        );
        assert!(fs::root_owned_file(std::path::Path::new("usr/bin/env")).is_err());
        assert!(fs::root_owned_file(std::path::Path::new("/usr/bin")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        // A system tool passes wherever the system itself is root-owned.
        let system = std::fs::canonicalize(root_tool).unwrap();
        let root_owned = system.ancestors().all(|p| {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)
        });
        if root_owned {
            assert_eq!(fs::root_owned_file(&system).unwrap(), system);
        }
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
        use crate::fd::AsFd;
        let base = std::env::temp_dir().join(format!("crystal-sys-watch-{}", std::process::id()));
        let directory = base.join("watched");
        std::fs::create_dir_all(&directory).unwrap();
        let mut watcher = watch::DirectoryWatcher::new(&directory).unwrap();
        assert!(!watcher.changed().unwrap());
        let config = directory.join("config.json");
        std::fs::write(&config, b"{}").unwrap();
        assert!(watcher.changed().unwrap());
        // Removal and moving out of the watched directory also signal readiness.
        let moved = directory.join("moved");
        std::fs::write(&moved, b"move").unwrap();
        assert!(watcher.changed().unwrap());
        let assert_polled_change = |watcher: &mut watch::DirectoryWatcher| {
            let mut fds = [crate::poll::PollFd::readable(watcher.as_fd())];
            assert_eq!(
                poll::wait(&mut fds, Some(std::time::Duration::ZERO)).unwrap(),
                1
            );
            assert!(watcher.changed().unwrap());
        };
        std::fs::remove_file(&config).unwrap();
        assert_polled_change(&mut watcher);
        std::fs::rename(&moved, base.join("moved")).unwrap();
        assert_polled_change(&mut watcher);
        // A burst exceeding 4 KiB of inotify events must drain completely in one call.
        for i in 0..150 {
            let file = directory.join(format!("burst-event-file-name-{i:04}.txt"));
            std::fs::write(&file, b"x").unwrap();
        }
        assert!(watcher.changed().unwrap());
        assert!(!watcher.changed().unwrap());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn uevent_socket_opens_and_reads_nonblocking() {
        let mut socket = uevent::UeventSocket::open().unwrap();
        // Nothing is pending in a quiet test run; the read must not block.
        while socket.read().unwrap().is_some() {}
        let mut usb = uevent::UeventSocket::open_subsystem("usb").unwrap();
        while usb.read().unwrap().is_some() {}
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
    fn spawn_resets_blocked_signal_mask_in_child() {
        let blocked = (1u64 << 0) | (1u64 << 1) | (1u64 << 14);
        let mut previous = 0u64;
        // SAFETY: block SIGTERM/SIGINT/SIGHUP on this test thread, then restore.
        unsafe {
            ffi::rt_sigprocmask(ffi::SIG_BLOCK, &blocked, &mut previous).unwrap();
        }
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "grep '^SigBlk:' /proc/self/status"])
            .stdout(std::process::Stdio::piped());
        let mut child = process::spawn(&mut cmd).unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child.wait().unwrap();
        // SAFETY: restore the thread's original signal mask.
        unsafe {
            ffi::rt_sigprocmask(ffi::SIG_SETMASK, &previous, std::ptr::null_mut()).unwrap();
        }
        assert_eq!(out.trim(), "SigBlk:\t0000000000000000");
    }

    #[test]
    fn monotonic_never_goes_back() {
        let first = time::monotonic();
        let second = time::monotonic();
        assert!(second >= first && first > std::time::Duration::ZERO);
        assert_eq!(time::MONOTONIC_CLOCK_ID, 1);
        let now = time::local_time().unwrap();
        assert!((1..=12).contains(&now.month) && (1..=31).contains(&now.day));
        assert!(now.hour < 24 && now.minute < 60 && now.year >= 2024);
    }

    #[test]
    fn raise_open_file_limit_reaches_the_hard_limit_and_children_get_the_old_one() {
        let read = || {
            let mut limit = ffi::Rlimit::default();
            // SAFETY: `limit` is a valid `rlimit64` to read into.
            unsafe { ffi::prlimit64(ffi::RLIMIT_NOFILE, std::ptr::null(), &mut limit) }.unwrap();
            limit
        };
        let before = read();
        let raised = process::raise_open_file_limit().unwrap();
        let after = read();
        assert_eq!(
            (raised, after.cur, after.max),
            (after.max, after.max, before.max)
        );
        let saved = process::ORIGINAL_NOFILE.load(std::sync::atomic::Ordering::Acquire);
        if saved == 0 {
            // Already at the hard limit: nothing to restore.
            assert_eq!(before.cur, before.max);
            return;
        }
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "ulimit -Sn"])
            .stdout(std::process::Stdio::piped());
        let mut child = process::spawn(&mut cmd).unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child.wait().unwrap();
        assert_eq!(out.trim(), (saved - 1).to_string());
    }

    #[test]
    fn prefer_efficiency_cores_and_spawn_restores_child_affinity() {
        let mut original = ffi::CpuSet::empty();
        // SAFETY: reading the test thread's current affinity mask.
        unsafe { ffi::sched_getaffinity(0, std::mem::size_of::<ffi::CpuSet>(), &mut original) }
            .unwrap();
        let pinned = process::prefer_efficiency_cores().unwrap();
        let mut after = ffi::CpuSet::empty();
        // SAFETY: as above.
        unsafe { ffi::sched_getaffinity(0, std::mem::size_of::<ffi::CpuSet>(), &mut after) }
            .unwrap();
        if pinned {
            assert_ne!(after, original);
            assert!(!after.is_empty());
            // A child spawned via `process::spawn` must get the full pre-pinning mask back.
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", "grep '^Cpus_allowed:' /proc/self/status"])
                .stdout(std::process::Stdio::piped());
            let mut child = process::spawn(&mut cmd).unwrap();
            let mut out = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut out)
                .unwrap();
            child.wait().unwrap();
            // Restore the test thread's affinity before asserting.
            // SAFETY: `original` is a full CPU set read above.
            unsafe {
                let _ = ffi::sched_setaffinity(0, std::mem::size_of::<ffi::CpuSet>(), &original);
            }
            let expected_low = format!("{:x}", original.bits[0]);
            let child_hex = out
                .trim()
                .strip_prefix("Cpus_allowed:")
                .unwrap()
                .trim()
                .trim_start_matches('0');
            assert!(
                child_hex.ends_with(expected_low.trim_start_matches('0')),
                "child affinity {child_hex} did not restore original {expected_low}"
            );
        } else {
            assert_eq!(after, original);
        }
    }

    #[test]
    fn parse_cpu_list_and_capacities() {
        assert_eq!(
            process::parse_cpu_list("4-11\n"),
            vec![4, 5, 6, 7, 8, 9, 10, 11]
        );
        assert_eq!(process::parse_cpu_list("0, 2, 4-6, 2"), vec![0, 2, 4, 5, 6]);
        assert_eq!(process::parse_cpu_list(""), Vec::<usize>::new());
        assert_eq!(
            process::efficiency_cpus_from_capacities(&[(0, 1024), (1, 1024), (2, 446), (3, 446)]),
            vec![2, 3]
        );
        assert_eq!(
            process::efficiency_cpus_from_capacities(&[(0, 1024), (1, 1024)]),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn statvfs_and_kernel_uapi_layouts_match_x86_64() {
        assert_eq!(std::mem::size_of::<ffi::Statfs>(), 120);
        assert_eq!(std::mem::size_of::<ffi::UtsName>(), 390);
        let space = fs::statvfs(std::path::Path::new("/")).unwrap();
        assert!(space.total_bytes > 0);
    }

    #[test]
    fn pty_spawns_and_reads_output_via_direct_ptmx_ioctls() {
        use std::io::Read as _;
        let pty = pty::Pty::spawn(
            c"/bin/sh",
            &[c"sh", c"-c", c"printf '%s' \"$CRYSTAL_PTY_TEST\""],
            &[(c"CRYSTAL_PTY_TEST", c"ok-direct")],
        )
        .unwrap();
        pty.resize(80, 24, 0, 0).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline && !out.ends_with(b"ok-direct") {
            match pty.master().read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut fds = [crate::poll::PollFd::readable(std::os::fd::AsFd::as_fd(
                        pty.master(),
                    ))];
                    let _ = poll::wait(&mut fds, Some(std::time::Duration::from_millis(50)));
                }
                Err(_) => break,
            }
        }
        assert_eq!(out, b"ok-direct");
    }
}

#[cfg(test)]
mod directory_watcher_tests {
    use crate::poll;

    #[test]
    fn read_as_user_reads_files_and_gives_up_on_fifos() {
        use std::os::unix::fs::MetadataExt;
        let base =
            std::env::temp_dir().join(format!("crystal-read-as-user-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let meta = std::fs::metadata(&base).unwrap();
        let me = crate::session::User {
            name: String::new(),
            uid: meta.uid(),
            gid: meta.gid(),
            gecos: String::new(),
            home: base.clone(),
            shell: std::path::PathBuf::new(),
            groups: super::ffi::getgroups().unwrap(),
        };
        let mut stuck = super::fs::StuckReads::new();
        let file = base.join("file");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(
            super::fs::read_as_user(&file, &me, 5, &mut stuck).unwrap(),
            b"hello"
        );
        assert!(super::fs::read_as_user(&file, &me, 4, &mut stuck).is_err());
        assert!(super::fs::read_as_user(&base, &me, 5, &mut stuck).is_err());
        assert_eq!(
            super::fs::read_as_user(std::path::Path::new("file"), &me, 5, &mut stuck)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        let fifo = base.join("fifo");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if made.is_ok_and(|status| status.success()) {
            // No writer ever opens it: the child stalls and is killed.
            let started = std::time::Instant::now();
            let deadline = std::time::Duration::from_millis(200);
            assert!(super::fs::read_as_user_within(&fifo, &me, 5, &mut stuck, deadline).is_err());
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        }
        std::fs::write(base.join("after"), b"x").unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn stuck_reads_are_left_behind_and_reaped_later() {
        let grace = std::time::Duration::from_millis(50);
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        assert!(super::fs::reap_within(&mut child, grace).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let mut stuck = super::fs::StuckReads::new();
        stuck.abandon(child);
        assert_eq!(stuck.len(), 1);
        // The kill lands: its pidfd turns readable, and reap collects it.
        let mut fds: Vec<_> = stuck
            .fds()
            .into_iter()
            .map(poll::PollFd::readable)
            .collect();
        assert_eq!(
            poll::wait(&mut fds, Some(std::time::Duration::from_secs(5))).unwrap(),
            1
        );
        drop(fds);
        stuck.reap();
        assert!(stuck.is_empty());
    }

    /// Run as root: `sudo <test binary> --ignored read_as_user_as_root`.
    #[test]
    #[ignore = "needs root"]
    fn read_as_user_as_root_refuses_links_to_root_files() {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(super::process::user_id(), 0, "run this test as root");
        let base =
            std::env::temp_dir().join(format!("crystal-read-as-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        let secret = base.join("secret");
        std::fs::write(&secret, b"secret").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let user = |uid, groups: Vec<u32>| crate::session::User {
            name: String::new(),
            uid,
            gid: uid,
            gecos: String::new(),
            home: base.clone(),
            shell: std::path::PathBuf::new(),
            groups,
        };
        let nobody = user(65534, vec![65534]);
        let mut stuck = super::fs::StuckReads::new();
        let root_groups = super::ffi::getgroups().unwrap();
        // nobody may not read root's 0600 file, directly or through a link.
        assert!(super::fs::read_as_user(&secret, &nobody, 64, &mut stuck).is_err());
        assert!(super::fs::read_as_user(&link, &nobody, 64, &mut stuck).is_err());
        // Group bits follow the user's groups, not the caller's.
        let group = base.join("group");
        std::fs::write(&group, b"group").unwrap();
        std::fs::set_permissions(&group, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::chown(&group, Some(0), Some(0)).unwrap();
        assert!(super::fs::read_as_user(&group, &nobody, 64, &mut stuck).is_err());
        std::os::unix::fs::chown(&group, Some(0), Some(4242)).unwrap();
        let member = user(65534, vec![65534, 4242]);
        assert_eq!(
            super::fs::read_as_user(&group, &member, 64, &mut stuck).unwrap(),
            b"group"
        );
        // Root's own access and groups are back afterwards.
        assert_eq!(super::ffi::getgroups().unwrap(), root_groups);
        assert_eq!(std::fs::read(&secret).unwrap(), b"secret");
        let public = base.join("public");
        std::fs::write(&public, b"public").unwrap();
        std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            super::fs::read_as_user(&public, &nobody, 64, &mut stuck).unwrap(),
            b"public"
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}

pub mod alsa;
pub mod crash;
pub mod power;
pub mod rfkill;
pub mod route;
pub mod secret_session;
pub mod session;
pub mod speech;
pub mod system;
pub mod users;
