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

    #[derive(Debug)]
    pub struct MappedFile {
        _private: (),
    }

    impl MappedFile {
        /// Gap: `MEMORY_MAP` of a file object, read-only and shared through
        /// the page cache. Until it exists this fails, and callers read the
        /// file instead (PORTING.md).
        pub fn open(path: &std::path::Path) -> std::io::Result<Self> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "crystal-sys LunaOS backend: no file mappings",
            ))
        }

        pub fn bytes(&self) -> &[u8] {
            luna_gap!("a file mapping")
        }
    }

    pub fn rename_noreplace(
        source: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<()> {
        luna_gap!("atomic filesystem rename with exclusive destination")
    }

    pub fn path_from_bytes(bytes: Vec<u8>) -> std::path::PathBuf {
        luna_gap!("construct a platform path from raw filesystem bytes")
    }

    pub fn is_socket(kind: &std::fs::FileType) -> bool {
        luna_gap!("object_kind::SOCKET reported through std::fs::FileType (BASIC_METADATA)")
    }

    pub fn is_block_device(kind: &std::fs::FileType) -> bool {
        luna_gap!("object_kind::BLOCK_DEVICE reported through std::fs::FileType (BASIC_METADATA)")
    }

    pub fn is_executable(metadata: &std::fs::Metadata) -> bool {
        luna_gap!("POSIX execute permission bits reported through std::fs::Metadata")
    }

    pub fn device_id(metadata: &std::fs::Metadata) -> u64 {
        luna_gap!("the volume identifier reported through std::fs::Metadata (st_dev)")
    }

    pub fn owner_id(metadata: &std::fs::Metadata) -> u32 {
        luna_gap!("object owner reported through std::fs::Metadata")
    }

    pub fn mode_bits(metadata: &std::fs::Metadata) -> u32 {
        luna_gap!("POSIX permission, setuid and sticky bits reported through std::fs::Metadata")
    }

    pub fn is_root_owned_and_protected(metadata: &std::fs::Metadata) -> bool {
        luna_gap!("object owner and POSIX write bits reported through std::fs::Metadata")
    }

    pub fn symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
        luna_gap!("create a symbolic link")
    }

    pub fn set_executable(path: &std::path::Path) -> std::io::Result<()> {
        luna_gap!("set POSIX execute permission bits on a file")
    }

    pub fn set_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
        luna_gap!("set POSIX permission bits on a file")
    }

    pub fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
        luna_gap!("creating a directory with given POSIX permission bits")
    }

    pub fn create_private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
        luna_gap!("creating a file with given POSIX permission bits")
    }

    pub fn open_regular(path: &std::path::Path) -> std::io::Result<std::fs::File> {
        let _ = path;
        luna_gap!("opening a file without blocking and checking it is a regular file")
    }

    pub fn sync_filesystem(file: &std::fs::File) -> std::io::Result<()> {
        luna_gap!("flushing one filesystem to its disk (syncfs)")
    }

    pub fn chown(path: &std::path::Path, uid: u32, gid: u32) -> std::io::Result<()> {
        luna_gap!("change a file's owner")
    }

    pub fn open_untrusted_file(path: &std::path::Path, max: u64) -> std::io::Result<std::fs::File> {
        luna_gap!(
            "opening a regular file without following a final symbolic link or blocking on a FIFO"
        )
    }

    pub fn fd_path(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<std::path::PathBuf> {
        let _ = fd;
        luna_gap!("resolving an open file handle to its filesystem path")
    }

    pub fn statvfs(path: &std::path::Path) -> std::io::Result<crate::fs::FsSpace> {
        luna_gap!("filesystem capacity query (statvfs)")
    }

    #[derive(Debug, Default)]
    pub struct StuckReads;

    impl StuckReads {
        pub fn new() -> Self {
            Self
        }

        pub fn fds(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
            luna_gap!("process exit handles for reads left running")
        }

        pub fn reap(&mut self) {
            luna_gap!("reaping reads left running")
        }

        pub fn len(&self) -> usize {
            0
        }

        pub fn is_empty(&self) -> bool {
            true
        }
    }

    pub fn read_as_user(
        path: &std::path::Path,
        user: &crate::session::User,
        max: u64,
        stuck: &mut StuckReads,
    ) -> std::io::Result<Vec<u8>> {
        luna_gap!("open a file with another user's access rights and groups without blocking")
    }

    pub fn root_owned_file(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        luna_gap!(
            "file owner and POSIX permission bits through std::fs::Metadata, and symbolic link resolution"
        )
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

    pub fn listener_from_fd(fd: OwnedFd) -> io::Result<UnixListener> {
        let _ = fd;
        luna_gap!("adopting a listening socket descriptor for wp_security_context_v1")
    }

    pub fn take_inherited_stream(fd: crate::fd::RawFd) -> io::Result<UnixStream> {
        use crate::fd::FromRawFd;
        // Through the unix-family std this module assumes: duplicate the
        // inherited descriptor close-on-exec, then close the original.
        // SAFETY: the parent handed this process `fd`; the caller
        // (`crate::net::take_inherited_stream`) takes each one once.
        let inherited = unsafe { UnixStream::from_raw_fd(fd) };
        inherited.try_clone()
    }

    pub fn peer_pid(_stream: &UnixStream) -> Option<u32> {
        None
    }

    /// Unknown, so a caller checking it refuses the peer.
    pub fn peer_uid(_stream: &UnixStream) -> Option<u32> {
        None
    }

    /// Unknown, like `peer_pid`: the peer is never taken for a Crystal app.
    /// Needs a kernel-attested peer task handle on a UNIX socket and the
    /// executable object it runs.
    pub fn peer_executable(_stream: &UnixStream) -> Option<String> {
        None
    }
}

pub mod shm {
    use std::fs::File;
    use std::io;
    use std::os::fd::BorrowedFd;

    pub struct Mapping {
        _private: (),
    }

    impl Mapping {
        pub fn new(fd: BorrowedFd<'_>, length: usize, offset: u64) -> io::Result<Self> {
            luna_gap!("MEMORY_MAP of a shareable memory object without copy-on-write")
        }

        pub fn bytes(&self) -> &[u8] {
            luna_gap!("a shared memory mapping")
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            luna_gap!("a shared memory mapping")
        }

        pub fn pixels_mut(&mut self) -> &mut [u32] {
            luna_gap!("a shared memory mapping")
        }
    }

    pub fn zero_pixels(pixels: &mut [u32]) {
        luna_gap!("decommitting pages of a shareable memory object (MADV_REMOVE)")
    }

    pub fn read_pixel_rows(
        file: &File,
        offset: u64,
        stride: usize,
        pixels: &mut [u32],
        width: usize,
        columns: usize,
    ) -> io::Result<()> {
        luna_gap!("positioned scatter reads from a shareable memory object")
    }

    pub fn memfd(name: &str) -> io::Result<File> {
        luna_gap!("an anonymous resizable memory object that MEMORY_MAP can map shared")
    }

    pub fn sealable_memfd(name: &str) -> io::Result<File> {
        luna_gap!("an anonymous memory object that can later be sealed immutable")
    }

    pub fn seal(file: &File) -> io::Result<()> {
        luna_gap!("sealing a memory object against writes, resizing, and seal changes")
    }

    pub fn is_sealed(file: &File) -> io::Result<bool> {
        luna_gap!("querying a received memory object's seals")
    }
}

pub mod pipe {
    use std::fs::File;
    use std::io;

    pub fn nonblocking_read_pipe() -> io::Result<(File, File)> {
        luna_gap!("OBJECT_CREATE(create_kind::PIPE) plus a nonblocking FILE_STATUS flag")
    }

    pub fn set_capacity(pipe: crate::fd::BorrowedFd<'_>, bytes: usize) -> io::Result<()> {
        luna_gap!("a settable buffer size on a PIPE object")
    }

    pub struct PeerWriter {
        _private: (),
    }

    impl PeerWriter {
        pub fn new(fd: crate::fd::OwnedFd) -> Result<Self, crate::fd::OwnedFd> {
            luna_gap!("a per-write nonblocking flag on pipes and sockets")
        }

        pub fn write(&self, bytes: &[u8]) -> io::Result<usize> {
            luna_gap!("a per-write nonblocking flag on pipes and sockets")
        }
    }

    impl crate::fd::AsFd for PeerWriter {
        fn as_fd(&self) -> crate::fd::BorrowedFd<'_> {
            luna_gap!("a per-write nonblocking flag on pipes and sockets")
        }
    }
}

pub mod random {
    use std::io;

    pub fn fill(bytes: &mut [u8]) -> io::Result<()> {
        luna_gap!("a kernel random source (getrandom equivalent)")
    }
}

pub mod process {
    use crate::fd::{BorrowedFd, RawFd};
    use std::io;
    use std::process::{Child, Command};

    pub fn spawn(command: &mut Command) -> io::Result<Child> {
        luna_gap!("TASK_CREATE(SPAWN_PROCESS) with default signal mask")
    }

    pub fn spawn_with_fd(
        command: &mut Command,
        fd: BorrowedFd<'_>,
        target: RawFd,
    ) -> io::Result<Child> {
        luna_gap!("TASK_CREATE(SPAWN_PROCESS, INHERIT_HANDLES) with a DUPLICATE_TO descriptor map")
    }

    pub fn spawn_confined(
        command: &mut Command,
        limits: crate::process::Confinement,
    ) -> io::Result<Child> {
        luna_gap!("TASK_CREATE(SPAWN_PROCESS) with resource limits, no capabilities and no network")
    }

    pub fn user_id() -> u32 {
        luna_gap!("OBJECT_QUERY(Handle::SELF, TASK_CREDENTIALS).uid")
    }

    pub fn exit_notifier(child: &Child) -> io::Result<crate::fd::OwnedFd> {
        luna_gap!("a task handle registrable in WAIT_SET for exit (pidfd equivalent)")
    }

    pub fn return_large_allocations() -> io::Result<()> {
        luna_gap!("a libc malloc tunable that unmaps freed large blocks (M_MMAP_THRESHOLD)")
    }

    pub fn trim_heap() {}

    pub fn signal_process(pid: u32, signal: crate::process::ProcessSignal) -> io::Result<()> {
        luna_gap!("SIGNAL_CONTROL delivery to a target task by pid")
    }

    pub fn signal_process_started(
        pid: u32,
        start_ticks: u64,
        signal: crate::process::ProcessSignal,
    ) -> io::Result<()> {
        luna_gap!(
            "SIGNAL_CONTROL through a task handle opened by pid and checked against its start time"
        )
    }

    pub fn efficiency_core_count() -> usize {
        luna_gap!("hybrid CPU topology query reporting efficiency cores")
    }

    pub fn prefer_efficiency_cores() -> io::Result<bool> {
        luna_gap!("setting task CPU affinity to efficiency cores")
    }

    pub fn raise_open_file_limit() -> io::Result<u64> {
        luna_gap!("per-task descriptor limit query and raise")
    }

    pub fn set_timer_slack(slack: std::time::Duration) -> io::Result<()> {
        luna_gap!("per-task timer slack for wakeup coalescing")
    }

    pub fn launch_origin(_pid: u32) -> crate::process::ProcessOrigin {
        crate::process::ProcessOrigin::default()
    }

    /// Gap: no task-parent query; every process looks parentless.
    pub fn parent_pid(_pid: u32) -> Option<u32> {
        None
    }

    /// Gap: no task-name query; every process is unnamed.
    pub fn name(_pid: u32) -> Option<String> {
        None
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
            Self::spawn_in_dir(program, argv, environment, None)
        }

        pub fn spawn_in_dir(
            program: &CStr,
            argv: &[&CStr],
            environment: &[(&CStr, &CStr)],
            cwd: Option<&std::path::Path>,
        ) -> io::Result<Self> {
            let _ = cwd;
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

        pub fn exit_notifier(&self) -> io::Result<std::os::fd::OwnedFd> {
            luna_gap!("a WAIT_SET-registrable handle for the PTY session's child task")
        }

        pub fn wait(self) -> io::Result<i32> {
            luna_gap!("TASK_WAIT for the PTY session's child and its exit status")
        }

        pub fn hang_up(self) -> Option<PtyChild> {
            luna_gap!("hang-up delivery to the PTY session, then a WAIT_SET-registrable child task")
        }
    }

    /// Requires a WAIT_SET-registrable handle for an exiting child task.
    pub struct PtyChild {
        _private: (),
    }

    impl PtyChild {
        pub fn reap(self) -> Option<Self> {
            luna_gap!("TASK_WAIT without blocking for the hung-up PTY child")
        }
    }

    impl std::os::fd::AsFd for PtyChild {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable handle for the hung-up PTY child")
        }
    }
}

pub mod watch {
    use std::io;
    use std::path::Path;

    pub struct DirectoryWatcher {
        _private: (),
    }

    impl std::os::fd::AsFd for DirectoryWatcher {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable directory change notification")
        }
    }

    impl DirectoryWatcher {
        pub fn empty() -> io::Result<Self> {
            luna_gap!("an empty directory change-notification object registrable in WAIT_SET")
        }

        pub fn add(&self, directory: &Path) -> io::Result<()> {
            let _ = directory;
            luna_gap!("adding a watched directory to a directory change-notification object")
        }

        pub fn new(directory: &Path) -> io::Result<Self> {
            let _ = directory;
            luna_gap!("a directory change-notification object registrable in WAIT_SET")
        }

        pub fn changed(&mut self) -> io::Result<bool> {
            luna_gap!("draining directory change notifications without blocking")
        }

        pub fn changed_named(&mut self, name: &std::ffi::OsStr) -> io::Result<bool> {
            let _ = name;
            luna_gap!("draining directory change notifications for one file name")
        }
    }
}

pub mod uevent {
    use crate::uevent::Uevent;
    use std::io;

    pub struct UeventSocket {
        _private: (),
    }

    impl std::os::fd::AsFd for UeventSocket {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable device event stream")
        }
    }

    impl UeventSocket {
        pub fn open() -> io::Result<Self> {
            luna_gap!("a device event stream (power supply and backlight changes)")
        }

        pub fn open_subsystem(_subsystem: &str) -> io::Result<Self> {
            luna_gap!("a subsystem-filtered device event stream")
        }

        pub fn read(&mut self) -> io::Result<Option<Uevent>> {
            luna_gap!("draining device events without blocking")
        }
    }
}

pub mod secret_session {
    use std::io;
    pub struct KeyPair {
        _private: (),
    }
    impl KeyPair {
        pub fn generate() -> io::Result<Self> {
            luna_gap!("the keyring session's Diffie-Hellman exchange")
        }
        pub fn public_key(&self) -> &[u8] {
            luna_gap!("the keyring session's Diffie-Hellman exchange")
        }
        pub fn derive(self, _peer_public: &[u8]) -> io::Result<SessionKey> {
            luna_gap!("the keyring session's Diffie-Hellman exchange")
        }
    }
    pub struct SessionKey {
        _private: (),
    }
    impl SessionKey {
        pub fn encrypt(&self, _plaintext: &[u8]) -> io::Result<crate::secret_session::Encrypted> {
            luna_gap!("AES-128-CBC for the keyring session")
        }
        pub fn decrypt(&self, _iv: &[u8], _ciphertext: &[u8]) -> io::Result<Vec<u8>> {
            luna_gap!("AES-128-CBC for the keyring session")
        }
    }
}

pub mod speech {
    use crate::net::UnixStream;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Child;

    pub fn dispatcher_socket(runtime_dir: Option<&Path>) -> Option<PathBuf> {
        luna_gap!("a system speech service address (speech-dispatcher or a native one)")
    }

    pub fn connect_dispatcher() -> io::Result<UnixStream> {
        luna_gap!("a connection to the system speech service")
    }

    pub fn start_dispatcher() -> io::Result<Child> {
        luna_gap!("starting the system speech service on demand")
    }

    pub fn start_synthesizer(rate: i32, language: Option<&str>) -> io::Result<Child> {
        luna_gap!("a speech synthesizer process that reads text on standard input")
    }
}

pub mod time {
    use crate::time::LocalTime;

    /// `clock_kind::MONOTONIC`, as Luna libc's `CLOCK_MONOTONIC`.
    pub const MONOTONIC_CLOCK_ID: u32 = 1;

    pub fn monotonic() -> std::time::Duration {
        luna_gap!("CLOCK_SAMPLE(MONOTONIC) exposed as libc clock_gettime(CLOCK_MONOTONIC)")
    }

    pub fn local_time() -> Option<LocalTime> {
        luna_gap!("CLOCK_SAMPLE(REALTIME) and libc localtime_r with timezone data")
    }
}

pub mod poll {
    use crate::poll::PollFd;
    use std::io;
    use std::os::fd::{AsFd, BorrowedFd};
    use std::time::Duration;

    pub fn wait(fds: &mut [PollFd<'_>], timeout: Option<Duration>) -> io::Result<usize> {
        luna_gap!("WAIT_SET CREATE/REGISTER(wait_events::READABLE, WRITABLE)/WAIT with timeout_ns")
    }

    pub struct Waker {
        _private: (),
    }

    impl Waker {
        pub fn new() -> io::Result<Self> {
            luna_gap!("a signalable event object registrable in WAIT_SET (eventfd equivalent)")
        }

        pub fn wake(&self) {
            luna_gap!("signalling a WAIT_SET event object")
        }

        pub fn drain(&self) -> bool {
            luna_gap!("resetting a WAIT_SET event object")
        }
    }

    impl AsFd for Waker {
        fn as_fd(&self) -> BorrowedFd<'_> {
            luna_gap!("a descriptor for the WAIT_SET event object")
        }
    }
}

pub mod signal {
    use crate::signal::Signal;
    use std::io;
    use std::os::fd::{AsFd, BorrowedFd};

    pub struct SignalStream {
        _private: (),
    }

    impl SignalStream {
        pub fn new(signals: &[Signal]) -> io::Result<Self> {
            luna_gap!("SIGNAL_CONTROL(SET_DISPOSITION) with signals queued to a WAIT_SET object")
        }

        pub fn read(&mut self) -> io::Result<Option<Signal>> {
            luna_gap!("SIGNAL_CONTROL(TAKE_PENDING)")
        }
    }

    impl AsFd for SignalStream {
        fn as_fd(&self) -> BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable signal queue")
        }
    }
}

pub mod drm {
    use std::io;
    use std::os::fd::{AsFd, BorrowedFd};
    use std::path::Path;

    #[derive(Clone)]
    pub struct Output {
        pub connector: u32,
        pub crtc: u32,
        pub width: u32,
        pub height: u32,
        pub refresh_hz: u32,
        pub internal: bool,
        pub name: String,
        pub mm_width: u32,
        pub mm_height: u32,
    }

    impl Output {
        pub fn refresh_mhz(&self) -> u32 {
            luna_gap!("the display's exact refresh rate")
        }

        pub fn refresh_rates(&self) -> Vec<u32> {
            luna_gap!("the refresh rates a display offers at its current size")
        }
    }

    pub struct CrtcState {
        _private: (),
    }

    pub struct Framebuffer {
        _private: (),
    }

    impl Framebuffer {
        pub fn pitch(&self) -> u32 {
            luna_gap!("a scan-out buffer object")
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            luna_gap!("MEMORY_MAP of a scan-out buffer object")
        }

        pub fn pixels_mut(&mut self) -> &mut [u32] {
            luna_gap!("MEMORY_MAP of a scan-out buffer object")
        }
    }

    pub struct Cursor {
        _private: (),
    }

    impl Cursor {
        pub fn size(&self) -> (u32, u32) {
            luna_gap!("a cursor-plane buffer object")
        }

        pub fn pitch(&self) -> u32 {
            luna_gap!("a cursor-plane buffer object")
        }

        pub fn bytes_mut(&mut self) -> &mut [u8] {
            luna_gap!("MEMORY_MAP of a cursor-plane buffer object")
        }
    }

    pub struct SyncobjDevice {
        _private: (),
    }

    pub struct SyncobjTimeline {
        _private: (),
    }

    impl SyncobjDevice {
        pub fn open_device(_device_number: u64) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DRM syncobj timelines are not available on Luna",
            ))
        }

        pub fn import_timeline(&self, _fd: BorrowedFd<'_>) -> io::Result<SyncobjTimeline> {
            luna_gap!("a DRM syncobj timeline handle")
        }

        pub fn create_timeline(&self) -> io::Result<(SyncobjTimeline, std::os::fd::OwnedFd)> {
            luna_gap!("a DRM syncobj timeline handle")
        }
    }

    impl SyncobjTimeline {
        pub fn export_sync_file(&self, _point: u64) -> io::Result<Option<std::os::fd::OwnedFd>> {
            luna_gap!("exporting a sync_file from a DRM syncobj timeline")
        }

        pub fn signal(&self, _point: u64) -> io::Result<()> {
            luna_gap!("signaling a DRM syncobj timeline")
        }

        pub fn wait_signaled(&self, _point: u64, _timeout_ns: u64) -> io::Result<()> {
            luna_gap!("waiting on a DRM syncobj timeline")
        }
    }

    pub struct Card {
        _private: (),
    }

    impl Card {
        pub fn open(path: &Path) -> io::Result<Self> {
            luna_gap!("a display-controller object (mode set, page flip, vblank events)")
        }

        pub fn syncobj_device(&self) -> io::Result<SyncobjDevice> {
            luna_gap!("DRM syncobj timelines on the display device")
        }

        pub fn create_cursor(&self) -> io::Result<Cursor> {
            luna_gap!("cursor-plane buffer allocation")
        }

        pub fn import_framebuffer(
            &self,
            dmabuf: &crate::gpu::DmabufRef<'_>,
        ) -> io::Result<Framebuffer> {
            luna_gap!("scanning out a GPU buffer object shared by handle")
        }

        pub fn device_number(&self) -> io::Result<u64> {
            luna_gap!("a stable identity for the display device")
        }

        pub fn gamma_size(&self, output: &Output) -> io::Result<u32> {
            luna_gap!("the size of a display pipe's gamma table")
        }

        pub fn gamma(&self, output: &Output) -> io::Result<[Vec<u16>; 3]> {
            luna_gap!("reading a display pipe's gamma table")
        }

        pub fn set_gamma(
            &self,
            output: &Output,
            red: &[u16],
            green: &[u16],
            blue: &[u16],
        ) -> io::Result<()> {
            luna_gap!("programming a display pipe's gamma table")
        }

        pub fn clear_gamma(&self, output: &Output) -> io::Result<()> {
            luna_gap!("bypassing a display pipe's gamma table")
        }

        pub fn has_color_matrix(&self, output: &Output) -> bool {
            luna_gap!("colour-matrix support on a display pipe")
        }

        pub fn set_color_matrix(
            &self,
            output: &Output,
            matrix: Option<[[f64; 3]; 3]>,
        ) -> io::Result<()> {
            luna_gap!("programming a display pipe's colour matrix")
        }

        pub fn edid(&self, output: &Output) -> io::Result<Option<Vec<u8>>> {
            luna_gap!("the connected display's EDID")
        }

        pub fn hdr_capable(&self, output: &Output) -> bool {
            luna_gap!("HDR signalling support on a display connector")
        }

        pub fn set_hdr(
            &self,
            output: &Output,
            metadata: Option<&crate::drm::HdrMetadata>,
        ) -> io::Result<()> {
            luna_gap!("switching a display connector to an HDR (BT.2100 PQ) signal")
        }

        pub fn destroy_cursor(&self, cursor: Cursor) {
            luna_gap!("cursor-plane buffer release")
        }

        pub fn show_cursor(&self, output: &Output, cursor: Option<&Cursor>) -> io::Result<()> {
            luna_gap!("a hardware cursor plane")
        }

        pub fn move_cursor(&self, output: &Output, x: i32, y: i32) -> io::Result<()> {
            luna_gap!("hardware cursor plane positioning")
        }

        pub fn outputs(&self) -> io::Result<Vec<Output>> {
            luna_gap!("display connector and mode enumeration")
        }

        pub fn create_framebuffer(&self, width: u32, height: u32) -> io::Result<Framebuffer> {
            luna_gap!("scan-out buffer allocation")
        }

        pub fn destroy_framebuffer(&self, framebuffer: Framebuffer) {
            luna_gap!("scan-out buffer release")
        }

        pub fn set_crtc(
            &self,
            output: &Output,
            framebuffer: Option<&Framebuffer>,
        ) -> io::Result<()> {
            luna_gap!("display mode set and power-down")
        }

        pub fn page_flip(&self, output: &Output, framebuffer: &Framebuffer) -> io::Result<()> {
            luna_gap!("vblank-synchronized page flip")
        }

        pub fn page_flip_async(
            &self,
            output: &Output,
            framebuffer: &Framebuffer,
        ) -> io::Result<()> {
            luna_gap!("an immediate (tearing) page flip")
        }

        pub fn async_flips(&self) -> bool {
            luna_gap!("immediate page flip support")
        }

        pub fn scanout_formats(&self, output: &Output) -> io::Result<Vec<(u32, u64)>> {
            luna_gap!("the buffer layouts a display pipe scans out")
        }

        pub fn set_refresh(&self, output: &mut Output, refresh_mhz: u32) -> io::Result<()> {
            luna_gap!("a seamless refresh-rate change")
        }

        pub fn read_flip_events(&self) -> io::Result<Vec<crate::drm::Flip>> {
            luna_gap!("page-flip completion as wait_events::READABLE")
        }

        pub fn set_master(&self, master: bool) -> io::Result<()> {
            luna_gap!("exclusive display ownership handoff for session switching")
        }

        pub fn save_crtc(&self, output: &Output) -> io::Result<CrtcState> {
            luna_gap!("reading the current display configuration")
        }

        pub fn restore_crtc(&self, state: &CrtcState) -> io::Result<()> {
            luna_gap!("restoring the console display configuration")
        }
    }

    impl AsFd for Card {
        fn as_fd(&self) -> BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable display object")
        }
    }
}

pub mod input {
    use crate::input::{AbsRange, InputConfig, KeyboardLeds, RawInputEvent, SeatEvent};
    use std::io;
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::path::Path;

    pub fn open_seat_device(path: &Path) -> io::Result<OwnedFd> {
        luna_gap!("opening a seat input device for a session broker")
    }

    pub fn revoke_device(fd: BorrowedFd<'_>) -> io::Result<()> {
        luna_gap!("revoking a handed-out input device handle")
    }

    pub struct InputSession {
        _private: (),
    }

    impl InputSession {
        pub fn open(_config: InputConfig) -> io::Result<Self> {
            luna_gap!("a seat-wide input session service (libinput on Linux)")
        }

        pub fn device_count(&self) -> usize {
            luna_gap!("input device count")
        }

        pub fn device_names(&self) -> Vec<String> {
            luna_gap!("input device names")
        }

        pub fn has_touch(&self) -> bool {
            luna_gap!("touchscreen discovery")
        }

        pub fn configure(&mut self, _config: InputConfig) {
            luna_gap!("input device configuration")
        }

        pub fn set_leds(&mut self, _leds: KeyboardLeds) {
            luna_gap!("keyboard indicator LED updates")
        }

        pub fn suspend(&mut self) {
            luna_gap!("suspending input on session switch")
        }

        pub fn resume(&mut self) -> io::Result<()> {
            luna_gap!("resuming input on session switch")
        }

        #[allow(clippy::ptr_arg)]
        pub fn read(&mut self, _out: &mut Vec<SeatEvent>) -> io::Result<()> {
            luna_gap!("nonblocking seat input reads")
        }
    }

    impl AsFd for InputSession {
        fn as_fd(&self) -> BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable input session")
        }
    }

    pub struct InputDevice {
        _private: (),
    }

    impl InputDevice {
        pub fn open(path: &Path) -> io::Result<Self> {
            luna_gap!("a keyboard/pointer event-stream object (i8042 has no user device yet)")
        }

        pub fn name(&self) -> String {
            luna_gap!("input device identity")
        }

        pub fn supports(&self, kind: u16, code: u16) -> bool {
            luna_gap!("input capability bitmaps")
        }

        pub fn has_property(&self, property: u16) -> bool {
            luna_gap!("input device properties")
        }

        pub fn abs_range(&self, axis: u16) -> Option<AbsRange> {
            luna_gap!("absolute axis ranges")
        }

        pub fn grab(&self, exclusive: bool) -> io::Result<()> {
            luna_gap!("exclusive input delivery")
        }

        pub fn set_leds(&mut self, _leds: KeyboardLeds) -> io::Result<()> {
            luna_gap!("keyboard indicator LED updates")
        }

        // The stub never pushes, but the signature must match the Linux backend.
        #[allow(clippy::ptr_arg)]
        pub fn read(&mut self, out: &mut Vec<RawInputEvent>) -> io::Result<()> {
            luna_gap!("nonblocking input event reads")
        }
    }

    impl AsFd for InputDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable input stream")
        }
    }
}

pub mod vt {
    use std::io;

    pub struct ActiveVtWatch {
        _private: (),
    }

    impl ActiveVtWatch {
        pub fn open() -> io::Result<Self> {
            luna_gap!("a pollable notification of the session on screen")
        }

        pub fn active(&mut self) -> io::Result<u16> {
            luna_gap!("the session on screen")
        }
    }

    impl std::os::fd::AsFd for ActiveVtWatch {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a pollable notification of the session on screen")
        }
    }

    pub struct Console {
        _private: (),
    }

    impl Console {
        pub fn open_controlling() -> io::Result<Self> {
            luna_gap!("a seat/session-switch service replacing Linux VT ioctls")
        }

        pub fn number(&self) -> u16 {
            luna_gap!("session identity")
        }

        pub fn enter_graphics(&mut self) -> io::Result<()> {
            luna_gap!("console graphics mode and session-switch notifications")
        }

        pub fn acknowledge_release(&self) -> io::Result<()> {
            luna_gap!("session release acknowledgement")
        }

        pub fn acknowledge_acquire(&self) -> io::Result<()> {
            luna_gap!("session acquire acknowledgement")
        }

        pub fn switch_to(&self, number: u16) -> io::Result<()> {
            luna_gap!("session switching")
        }

        pub fn keep_graphics_on_drop(&mut self) {
            luna_gap!("seamless graphics handoff on exit")
        }

        pub fn restore(&mut self) {
            luna_gap!("console text-mode restore")
        }
    }
}

pub mod system {
    use crate::system::{
        CpuTimes, DetailedMemory, DiskStat, GpuStat, Memory, NetStat, PowerStat, ProcessInfo,
        ProcessUsage, SystemSummary,
    };
    use std::io;
    pub fn cpu_times() -> io::Result<CpuTimes> {
        luna_gap!("system-wide CPU busy and idle time (SYSTEM_QUERY)")
    }
    pub fn per_cpu_times() -> io::Result<Vec<CpuTimes>> {
        luna_gap!("per-processor CPU busy and idle times (SYSTEM_QUERY)")
    }
    pub fn cpu_freq_scale() -> io::Result<f32> {
        luna_gap!("aggregate current-to-maximum CPU frequency ratio")
    }
    pub fn per_cpu_freq_scales() -> io::Result<Vec<f32>> {
        luna_gap!("per-processor current-to-maximum CPU frequency ratios")
    }
    pub fn memory() -> io::Result<Memory> {
        luna_gap!("total and available physical memory (SYSTEM_QUERY)")
    }
    pub fn detailed_memory() -> io::Result<DetailedMemory> {
        luna_gap!("detailed physical, cache, swap, and commit memory statistics (SYSTEM_QUERY)")
    }
    pub fn processes() -> io::Result<Vec<ProcessUsage>> {
        luna_gap!("enumerating the user's tasks with CPU time and resident size")
    }
    pub fn detailed_processes() -> io::Result<Vec<ProcessInfo>> {
        luna_gap!(
            "enumerating tasks with state, parent pid, threads, command line, and I/O counters"
        )
    }
    pub fn gpu_memory_kib() -> io::Result<u64> {
        luna_gap!("per-task GPU buffer accounting")
    }

    pub fn cgroup_usage(cgroup: &str) -> io::Result<crate::system::CgroupUsage> {
        luna_gap!("per-service memory accounting and membership (a resource group of tasks)")
    }
    pub fn disk_stats() -> io::Result<Vec<DiskStat>> {
        luna_gap!("block-device read/write throughput counters")
    }
    pub fn net_stats() -> io::Result<Vec<NetStat>> {
        luna_gap!("network-interface receive/transmit byte counters")
    }
    pub fn gpu_stats() -> io::Result<Vec<GpuStat>> {
        luna_gap!("GPU utilization, frequency, temperature, and VRAM telemetry")
    }
    pub fn power_stats() -> io::Result<PowerStat> {
        luna_gap!("system power draw, battery energy, and package energy counters")
    }
    pub fn system_summary() -> io::Result<SystemSummary> {
        luna_gap!("CPU model/frequency, uptime, load average, and kernel version (SYSTEM_QUERY)")
    }
}

pub mod users {
    use crate::users::{Group, User};
    use std::io;
    pub fn by_name(_name: &str) -> io::Result<User> {
        luna_gap!("a user database lookup by name, with the user's groups")
    }
    pub fn by_uid(_uid: u32) -> io::Result<User> {
        luna_gap!("a user database lookup by user ID, with the user's groups")
    }
    pub fn list(_keep: &mut dyn FnMut(&User) -> bool, _limit: usize) -> Vec<User> {
        luna_gap!("listing the user database's accounts")
    }
    pub fn group(_name: &str) -> io::Result<Group> {
        luna_gap!("a group database lookup by name")
    }
}

pub mod power {
    use std::io;
    use std::process::Child;
    pub fn battery() -> Option<crate::power::Battery> {
        luna_gap!("battery state and discharge rate")
    }
    pub fn brightness() -> Option<u8> {
        luna_gap!("reading the display backlight")
    }
    pub fn set_brightness(_percent: u8) -> io::Result<()> {
        luna_gap!("setting the display backlight")
    }
    pub fn backlight() -> Option<crate::power::Backlight> {
        luna_gap!("naming the display backlight and its range")
    }
    pub fn charge_limit() -> Option<crate::power::ChargeLimit> {
        luna_gap!("reading the battery charge limit")
    }
    pub fn set_charge_limit(_enabled: bool) -> io::Result<()> {
        luna_gap!("setting the battery charge limit")
    }
    pub fn platform_profile() -> Option<crate::power::PlatformProfile> {
        luna_gap!("reading the ACPI platform power profile")
    }
    pub fn set_platform_profile(_profile: &str) -> io::Result<()> {
        luna_gap!("setting the ACPI platform power profile")
    }
    pub fn perform(_action: crate::power::SystemAction) -> io::Result<Option<Child>> {
        luna_gap!("machine suspend, reboot, and power-off transitions")
    }
}

pub mod crash {
    use std::io;
    use std::process::Command;

    pub struct CrashWatcher {
        _private: (),
    }

    impl std::os::fd::AsFd for CrashWatcher {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a WAIT_SET-registrable crash notification")
        }
    }

    impl CrashWatcher {
        pub fn open() -> io::Result<Self> {
            luna_gap!("a store of crashed processes with change notification")
        }

        pub fn changed(&mut self) -> io::Result<bool> {
            luna_gap!("draining crash notifications without blocking")
        }

        pub fn crashes(&self) -> io::Result<Vec<crate::crash::Crash>> {
            luna_gap!("listing the calling user's crashed processes")
        }

        pub fn report_command(&self, crash: &crate::crash::Crash) -> Command {
            let _ = crash;
            luna_gap!("a crash report (stack trace) tool")
        }
    }
}

pub mod rfkill {
    use std::io;
    pub struct Rfkill {
        _private: (),
    }
    impl std::os::fd::AsFd for Rfkill {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a waitable radio kill-switch notification descriptor")
        }
    }
    impl Rfkill {
        pub fn open() -> io::Result<Self> {
            luna_gap!("radio kill-switch state and notifications")
        }
        pub fn read(&mut self) -> io::Result<bool> {
            luna_gap!("draining radio kill-switch notifications")
        }
        pub fn radios(&self) -> &[crate::rfkill::Radio] {
            luna_gap!("radio kill-switch state")
        }
        pub fn set_blocked(
            &mut self,
            _kind: Option<crate::rfkill::RadioKind>,
            _blocked: bool,
        ) -> io::Result<()> {
            luna_gap!("setting a radio kill switch")
        }
    }
}

pub mod route {
    use std::io;
    pub struct Monitor {
        _private: (),
    }
    impl std::os::fd::AsFd for Monitor {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a waitable network notification descriptor")
        }
    }
    impl Monitor {
        pub fn open() -> io::Result<Self> {
            luna_gap!("network link and address notifications")
        }
        pub fn links_only() -> io::Result<Self> {
            luna_gap!("network link notifications")
        }
        pub fn changed(&mut self) -> io::Result<bool> {
            luna_gap!("draining network notifications")
        }
    }
    pub fn links() -> io::Result<Vec<crate::route::Link>> {
        luna_gap!("network link and address snapshot")
    }
    pub fn hostname() -> io::Result<String> {
        luna_gap!("reading the hostname")
    }
}

pub mod alsa {
    use std::io;
    pub struct ControlMonitor {
        _private: (),
    }
    impl std::os::fd::AsFd for ControlMonitor {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            luna_gap!("a waitable audio mixer notification descriptor")
        }
    }
    impl ControlMonitor {
        pub fn open(_card: u32) -> io::Result<Self> {
            luna_gap!("audio mixer change notifications")
        }
        pub fn drain(&mut self) -> io::Result<bool> {
            luna_gap!("draining audio mixer notifications")
        }
    }
    pub fn cards() -> io::Result<Vec<crate::alsa::MixerCard>> {
        luna_gap!("direct audio hardware mixer enumeration")
    }
    pub fn set_playback_volume(_card: u32, _percent: u32) -> io::Result<()> {
        luna_gap!("setting audio playback volume")
    }
    pub fn set_playback_muted(_card: u32, _muted: bool) -> io::Result<()> {
        luna_gap!("setting audio playback mute")
    }
    pub fn set_capture_volume(_card: u32, _percent: u32) -> io::Result<()> {
        luna_gap!("setting audio capture volume")
    }
    pub fn set_capture_muted(_card: u32, _muted: bool) -> io::Result<()> {
        luna_gap!("setting audio capture mute")
    }
}

pub mod gpu {
    use crate::gpu::{Blend, CopiedPart, Dmabuf, DmabufRef, Format};
    use std::io;
    use std::os::fd::OwnedFd;

    pub const PUSH_BYTES: usize = 128;

    #[derive(Clone)]
    pub struct Device {
        _private: (),
    }

    pub struct Image {
        _private: (),
    }

    pub struct Pipeline {
        _private: (),
    }

    pub struct Frame {
        _private: (),
    }

    impl Device {
        pub fn open(node: Option<u64>, allow_software: bool) -> io::Result<Self> {
            luna_gap!(
                "a GPU driver with a Vulkan 1.3 ICD (dma-buf import/export, DRM format modifiers, sync_file)"
            )
        }

        pub fn release_completed(&self) {
            luna_gap!("GPU completion fences")
        }

        pub fn trim_uploads(&self, _now: std::time::Instant) -> Option<std::time::Instant> {
            luna_gap!("GPU completion fences")
        }

        pub fn open_hardware(node: Option<u64>) -> io::Result<Self> {
            luna_gap!(
                "a GPU driver with a Vulkan 1.3 ICD (dma-buf import/export, DRM format modifiers, sync_file)"
            )
        }

        pub fn name(&self) -> &str {
            luna_gap!("GPU device identification")
        }

        pub fn primary_node(&self) -> Option<u64> {
            luna_gap!("GPU device identification")
        }

        pub fn render_node(&self) -> Option<u64> {
            luna_gap!("an unprivileged GPU render node clients can open")
        }

        pub fn texture_modifiers(&self, format: Format) -> Vec<u64> {
            luna_gap!("GPU buffer layout (modifier) queries")
        }

        pub fn scanout_modifiers(&self, format: Format) -> Vec<u64> {
            luna_gap!("GPU buffer layout (modifier) queries")
        }

        pub fn create_image(&self, width: u32, height: u32, format: Format) -> io::Result<Image> {
            luna_gap!("GPU image allocation")
        }

        pub fn create_scanout(
            &self,
            width: u32,
            height: u32,
            format: Format,
            modifier: u64,
        ) -> io::Result<(Image, Dmabuf)> {
            luna_gap!("exportable GPU buffer objects shared by handle")
        }

        pub fn import_dmabuf(&self, dmabuf: &DmabufRef<'_>) -> io::Result<Image> {
            luna_gap!("importing a client's GPU buffer object by handle")
        }

        pub fn import_dmabuf_readable(&self, dmabuf: &DmabufRef<'_>) -> io::Result<Image> {
            luna_gap!("importing a client's GPU buffer object by handle for read-back")
        }

        pub fn create_pipeline(
            &self,
            vertex: &[u32],
            fragment: &[u32],
            blend: Blend,
        ) -> io::Result<Pipeline> {
            luna_gap!("a SPIR-V shader compiler in the GPU driver")
        }

        pub fn begin_frame(&self) -> io::Result<Frame> {
            luna_gap!("GPU command submission")
        }

        pub fn read_pixels(&self, image: &Image) -> io::Result<Vec<u32>> {
            luna_gap!("GPU-to-CPU readback")
        }

        #[allow(clippy::ptr_arg)]
        pub fn read_pixels_into(&self, image: &Image, pixels: &mut Vec<u32>) -> io::Result<()> {
            luna_gap!("GPU-to-CPU readback")
        }
    }

    impl Image {
        pub fn width(&self) -> u32 {
            luna_gap!("GPU image allocation")
        }

        pub fn height(&self) -> u32 {
            luna_gap!("GPU image allocation")
        }

        pub fn format(&self) -> Format {
            luna_gap!("GPU image allocation")
        }
    }

    impl Frame {
        #[allow(clippy::too_many_arguments)]
        pub fn upload(
            &mut self,
            image: &Image,
            x: u32,
            y: u32,
            width: u32,
            height: u32,
            pixels: &[u32],
            stride: usize,
        ) -> io::Result<()> {
            luna_gap!("GPU transfer commands")
        }

        pub fn copy_parts(
            &mut self,
            from: &Image,
            to: &Image,
            parts: &[CopiedPart],
        ) -> io::Result<bool> {
            luna_gap!("GPU transfer commands")
        }

        pub fn prepare_sample(&mut self, image: &Image) {
            luna_gap!("GPU rendering commands (pre-pass texture layout transition)")
        }

        pub fn render(
            &mut self,
            target: &Image,
            area: (i32, i32, u32, u32),
            clear: Option<[f32; 4]>,
        ) {
            luna_gap!("GPU rendering commands")
        }

        pub fn scissor(&mut self, x: i32, y: i32, width: u32, height: u32) {
            luna_gap!("GPU rendering commands")
        }

        pub fn draw(&mut self, pipeline: &Pipeline, textures: &[&Image], push: &[u8]) {
            luna_gap!("GPU rendering commands")
        }

        pub fn clear(&mut self, x: i32, y: i32, width: u32, height: u32, color: [f32; 4]) {
            luna_gap!("GPU rendering commands (a rectangle clear)")
        }

        pub fn submit(self) -> io::Result<Option<OwnedFd>> {
            luna_gap!("GPU submission with a waitable completion fence (wait_events::READABLE)")
        }

        pub fn wait(&mut self, sync_file: OwnedFd) -> io::Result<()> {
            luna_gap!("GPU waits on a fence handle from another process")
        }
    }

    pub fn read_fence(dmabuf: std::os::fd::BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> {
        luna_gap!("the pending-writer fence of a shared GPU buffer object")
    }

    pub fn write_fence(dmabuf: std::os::fd::BorrowedFd<'_>, sync_file: OwnedFd) -> io::Result<()> {
        luna_gap!("attaching a completion fence to a shared GPU buffer object")
    }
}

pub mod xkb {
    use crate::input::KeyboardLeds;
    use crate::xkb::{ComposeStatus, ModifiersState, RuleNames};
    use std::io;

    pub struct Keymap;
    pub struct State;
    pub struct ComposeState;

    impl Keymap {
        pub fn from_names(_names: &RuleNames<'_>) -> io::Result<Self> {
            luna_gap!("XKB keymap compilation via libxkbcommon")
        }

        pub fn from_string(_text: &str) -> io::Result<Self> {
            luna_gap!("XKB keymap parsing via libxkbcommon")
        }

        pub fn to_string(&self) -> io::Result<String> {
            luna_gap!("XKB keymap serialization via libxkbcommon")
        }

        pub fn num_layouts(&self) -> u32 {
            luna_gap!("XKB keymap layout count")
        }

        pub fn layout_name(&self, _index: u32) -> Option<String> {
            luna_gap!("XKB keymap layout names")
        }

        pub fn new_state(&self) -> io::Result<State> {
            luna_gap!("XKB keyboard state via libxkbcommon")
        }

        pub fn new_compose(&self, _locale: &str) -> io::Result<ComposeState> {
            luna_gap!("XKB Compose table via libxkbcommon")
        }
    }

    impl State {
        pub fn update_key(&mut self, _evdev_key: u32, _pressed: bool) -> bool {
            luna_gap!("XKB key state update")
        }

        pub fn update_mask(
            &mut self,
            _depressed: u32,
            _latched: u32,
            _locked: u32,
            _depressed_layout: u32,
            _latched_layout: u32,
            _locked_layout: u32,
        ) {
            luna_gap!("XKB modifier mask update")
        }

        pub fn set_locked_layout(&mut self, _group: u32) {
            luna_gap!("XKB layout group switch")
        }

        pub fn modifiers(&self) -> ModifiersState {
            luna_gap!("XKB modifier serialization")
        }

        pub fn leds(&self) -> KeyboardLeds {
            luna_gap!("XKB LED state")
        }

        pub fn mod_active(&self, _name: &str) -> bool {
            luna_gap!("XKB modifier query")
        }

        pub fn key_sym(&self, _evdev_key: u32) -> u32 {
            luna_gap!("XKB keysym lookup")
        }

        pub fn key_utf8(&self, _evdev_key: u32) -> Option<String> {
            luna_gap!("XKB UTF-8 key lookup")
        }

        pub fn key_level_char(&self, _evdev_key: u32, _layout: u32, _level: u32) -> Option<char> {
            luna_gap!("XKB per-layout key lookup")
        }
    }

    impl ComposeState {
        pub fn feed(&mut self, _keysym: u32) -> ComposeStatus {
            luna_gap!("XKB Compose feed")
        }

        pub fn reset(&mut self) {
            luna_gap!("XKB Compose reset")
        }
    }
}

pub mod session {
    use crate::session::{Message, User};
    use std::io;
    use std::path::Path;
    use std::process::Child;

    type Callback<'a> = dyn FnMut(Message<'_>) -> Option<String> + 'a;

    /// Requires a LunaOS login authority (the PAM equivalent): credential
    /// verification, account checks, and session registration.
    pub struct Pam {
        _private: (),
    }

    impl Pam {
        pub fn start(service: &str, user: &str) -> io::Result<Self> {
            luna_gap!("a login authority transaction (PAM pam_start)")
        }

        pub fn authenticate(&mut self, callback: &mut Callback<'_>) -> Result<(), String> {
            luna_gap!("login authority credential verification")
        }

        pub fn account(&mut self, callback: &mut Callback<'_>) -> Result<bool, String> {
            luna_gap!("login authority account checks")
        }

        pub fn change_token(&mut self, callback: &mut Callback<'_>) -> Result<(), String> {
            luna_gap!("login authority password change")
        }

        pub fn wrong_credentials(&self) -> bool {
            luna_gap!("login authority failure reasons")
        }

        pub fn user(&self) -> io::Result<String> {
            luna_gap!("the account a login authority settled on")
        }

        pub fn set_tty(&mut self, tty: &str) -> io::Result<()> {
            luna_gap!("login authority terminal item")
        }

        pub fn set_env(&mut self, name: &str, value: &str) -> io::Result<()> {
            luna_gap!("login authority session environment")
        }

        pub fn open_session(&mut self, callback: &mut Callback<'_>) -> Result<(), String> {
            luna_gap!("session registration with a seat manager")
        }

        pub fn env(&self) -> Vec<(String, String)> {
            luna_gap!("login authority session environment")
        }
    }

    pub fn spawn(
        user: &User,
        tty: &Path,
        env: &[(String, String)],
        argv: &[String],
        inherit: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> io::Result<Child> {
        luna_gap!("TASK_CREATE with credentials, a session, and a controlling terminal")
    }

    pub fn release_tty(tty: &Path) -> io::Result<()> {
        luna_gap!("terminal ownership changes")
    }

    pub fn free_vt() -> io::Result<u16> {
        luna_gap!("virtual terminal allocation")
    }

    pub fn activate_vt(number: u16) -> io::Result<()> {
        luna_gap!("virtual terminal switching")
    }

    pub fn active_vt() -> io::Result<u16> {
        luna_gap!("the active virtual terminal query")
    }
}
