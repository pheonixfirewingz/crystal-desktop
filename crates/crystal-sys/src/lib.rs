//! Crystal's single operating-system boundary.
//!
//! Every other Crystal crate reaches the host OS only through this crate:
//! descriptor ownership, Unix-domain sockets with descriptor and credential
//! passing, anonymous shared memory and shared mappings, pipes, PTY-backed
//! child processes, readiness waiting, wakeups, signals, directory change
//! notification, credentials, local wall-clock time, and the direct-hardware
//! session (DRM/KMS scan-out, evdev input, and virtual-terminal control).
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
    /// Atomically renames a path only if the destination does not exist.
    pub fn rename_noreplace(
        source: &std::path::Path,
        target: &std::path::Path,
    ) -> std::io::Result<()> {
        crate::platform::fs::rename_noreplace(source, target)
    }

    /// Builds a Unix path from bytes read from a filesystem interchange format.
    pub fn path_from_bytes(bytes: Vec<u8>) -> std::path::PathBuf {
        crate::platform::fs::path_from_bytes(bytes)
    }

    /// Positioned `read_at`/`write_at` I/O on files.
    pub use crate::platform::fs::FileExt;
    pub use std::fs::{
        File, OpenOptions, canonicalize, create_dir, create_dir_all, metadata, read, read_dir,
        read_to_string, remove_dir_all, remove_file, rename, symlink_metadata, write,
    };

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

    /// A read-write shared mapping of a descriptor range. Map only memory the
    /// process itself sized (its own memfds or DRM dumb buffers): a peer that
    /// truncates a mapped file would fault the mapping process.
    pub use crate::platform::shm::Mapping;

    /// Creates an anonymous, close-on-exec, resizable memory file.
    pub fn memfd(name: &str) -> io::Result<File> {
        crate::platform::shm::memfd(name)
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
pub mod poll {
    use crate::fd::BorrowedFd;
    use std::io;
    use std::time::Duration;

    /// A pollable counter another thread can signal. Wakes coalesce: many
    /// `wake` calls before one `drain` produce a single readiness event.
    pub use crate::platform::poll::Waker;

    /// Most descriptors one [`wait`] call accepts.
    pub const MAX_FDS: usize = 32;

    /// One descriptor watched for readability (hang-up and error count as
    /// ready, so the owner observes the failure on its next read).
    pub struct PollFd<'a> {
        pub(crate) fd: BorrowedFd<'a>,
        pub(crate) ready: bool,
    }

    impl<'a> PollFd<'a> {
        pub fn readable(fd: BorrowedFd<'a>) -> Self {
            Self { fd, ready: false }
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
    /// threads so every thread inherits the blocked mask; spawned child
    /// processes get a reset mask from `std::process`.
    pub use crate::platform::signal::SignalStream;
}

/// Direct DRM/KMS scan-out with dumb buffers.
pub mod drm {
    pub use crate::platform::drm::{Card, CrtcState, Framebuffer, Output};
}

/// Kernel evdev input devices.
pub mod input {
    pub use crate::platform::input::InputDevice;

    pub const EV_SYN: u16 = 0x00;
    pub const EV_KEY: u16 = 0x01;
    pub const EV_REL: u16 = 0x02;
    pub const EV_ABS: u16 = 0x03;
    pub const SYN_REPORT: u16 = 0;
    pub const SYN_DROPPED: u16 = 3;
    pub const REL_X: u16 = 0x00;
    pub const REL_Y: u16 = 0x01;
    pub const REL_HWHEEL: u16 = 0x06;
    pub const REL_WHEEL: u16 = 0x08;
    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const BTN_LEFT: u16 = 0x110;
    pub const BTN_RIGHT: u16 = 0x111;
    pub const BTN_MIDDLE: u16 = 0x112;
    pub const BTN_TOOL_FINGER: u16 = 0x145;
    pub const BTN_TOUCH: u16 = 0x14a;
    pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
    pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
    pub const BTN_TOOL_QUADTAP: u16 = 0x14f;
    pub const KEY_A: u16 = 30;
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
    pub use crate::platform::vt::Console;
}

/// Pseudoterminal-backed child sessions.
pub mod pty {
    pub use crate::platform::pty::Pty;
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

pub mod power {
    pub use crate::platform::power::{battery, brightness, set_brightness};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Battery {
        pub percent: u8,
        pub charging: bool,
        /// Estimated minutes until empty while discharging.
        pub minutes_left: Option<u32>,
        /// Full charge as a percentage of the design capacity, when reported.
        pub health_percent: Option<u8>,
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
                event.subsystem = subsystem.to_owned();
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
            let _: fn(Vec<u8>) -> std::path::PathBuf = b::fs::path_from_bytes;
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
            let _: fn() -> io::Result<Vec<crate::route::Link>> = b::route::links;
            let _: fn() -> io::Result<String> = b::route::hostname;
            let _: fn() -> io::Result<b::route::Monitor> = b::route::Monitor::open;
            let _: fn(&mut b::route::Monitor) -> io::Result<bool> = b::route::Monitor::changed;
            let _: fn() -> Option<crate::power::Battery> = b::power::battery;
            let _: fn() -> Option<u8> = b::power::brightness;
            let _: fn(u8) -> io::Result<()> = b::power::set_brightness;
            let _: fn() -> Option<crate::time::LocalTime> = b::time::local_time;
            let _: fn() -> io::Result<b::uevent::UeventSocket> = b::uevent::UeventSocket::open;
            let _: fn(&mut b::uevent::UeventSocket) -> io::Result<Option<crate::uevent::Uevent>> =
                b::uevent::UeventSocket::read;
            let _: fn(BorrowedFd<'_>, usize, u64) -> io::Result<b::shm::Mapping> =
                b::shm::Mapping::new;
            let _: fn(&b::shm::Mapping) -> &[u8] = b::shm::Mapping::bytes;
            let _: fn(&mut b::shm::Mapping) -> &mut [u8] = b::shm::Mapping::bytes_mut;
            let _: fn(&mut [crate::poll::PollFd<'_>], Option<std::time::Duration>) -> io::Result<usize> =
                b::poll::wait;
            let _: fn() -> io::Result<b::poll::Waker> = b::poll::Waker::new;
            let _: fn(&b::poll::Waker) = b::poll::Waker::wake;
            let _: fn(&b::poll::Waker) -> bool = b::poll::Waker::drain;
            let _: fn(&Child) -> io::Result<OwnedFd> = b::process::exit_notifier;
            let _: fn() -> io::Result<()> = b::process::return_large_allocations;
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
            let _: fn(&b::drm::Card) -> io::Result<usize> = b::drm::Card::read_flip_events;
            let _: fn(&b::drm::Card, bool) -> io::Result<()> = b::drm::Card::set_master;
            let _: fn(&b::drm::Card, &b::drm::Output) -> io::Result<b::drm::CrtcState> =
                b::drm::Card::save_crtc;
            let _: fn(&b::drm::Card, &b::drm::CrtcState) -> io::Result<()> =
                b::drm::Card::restore_crtc;
            let _: fn(&b::drm::Framebuffer) -> u32 = b::drm::Framebuffer::pitch;
            let _: fn(&mut b::drm::Framebuffer) -> &mut [u8] = b::drm::Framebuffer::bytes_mut;
            let _: fn(&Path) -> io::Result<b::input::InputDevice> = b::input::InputDevice::open;
            let _: fn(&b::input::InputDevice) -> String = b::input::InputDevice::name;
            let _: fn(&b::input::InputDevice, u16, u16) -> bool =
                b::input::InputDevice::supports;
            let _: fn(&b::input::InputDevice, u16) -> bool = b::input::InputDevice::has_property;
            let _: fn(&b::input::InputDevice, u16) -> Option<crate::input::AbsRange> =
                b::input::InputDevice::abs_range;
            let _: fn(&b::input::InputDevice, bool) -> io::Result<()> = b::input::InputDevice::grab;
            let _: fn(
                &mut b::input::InputDevice,
                &mut Vec<crate::input::RawInputEvent>,
            ) -> io::Result<()> = b::input::InputDevice::read;
            let _: fn() -> io::Result<b::vt::Console> = b::vt::Console::open_controlling;
            let _: fn(&b::vt::Console) -> u16 = b::vt::Console::number;
            let _: fn(&mut b::vt::Console) -> io::Result<()> = b::vt::Console::enter_graphics;
            let _: fn(&b::vt::Console) -> io::Result<()> = b::vt::Console::acknowledge_release;
            let _: fn(&b::vt::Console) -> io::Result<()> = b::vt::Console::acknowledge_acquire;
            let _: fn(&b::vt::Console, u16) -> io::Result<()> = b::vt::Console::switch_to;
            let _: fn(&mut b::vt::Console) = b::vt::Console::restore;
        })+};
    }

    #[test]
    fn luna_stub_mirrors_every_linux_signature() {
        assert_backend_signatures!(linux, luna);
    }
}
