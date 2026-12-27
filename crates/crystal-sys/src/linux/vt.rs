//! Linux virtual-terminal control for a compositor started from a VT login.

use super::ffi;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

const KDSETMODE: usize = 0x4b3a;
const KDGKBMODE: usize = 0x4b44;
const KDSKBMODE: usize = 0x4b45;
const VT_SETMODE: usize = 0x5602;
const VT_RELDISP: usize = 0x5605;
const VT_ACTIVATE: usize = 0x5606;
/// `_IOR('T', 0x32, unsigned int)`: the real device behind a TTY descriptor.
const TIOCGDEV: usize = 0x8004_5432;
const KD_TEXT: usize = 0;
const KD_GRAPHICS: usize = 1;
const K_OFF: usize = 4;
const VT_AUTO: i8 = 0;
const VT_PROCESS: i8 = 1;
const VT_ACKACQ: usize = 2;
const TTY_MAJOR: u32 = 4;
const SIGUSR1: i16 = 10;
const SIGUSR2: i16 = 12;

#[repr(C)]
#[derive(Default)]
struct VtMode {
    mode: i8,
    waitv: i8,
    relsig: i16,
    acqsig: i16,
    frsig: i16,
}

/// Which VT is on screen, watched without polling: the kernel notifies
/// `/sys/class/tty/tty0/active` on every switch. Wait for it with
/// [`crate::poll::PollFd::attribute_changed`], then call [`Self::active`],
/// which also re-arms the notification.
pub struct ActiveVtWatch {
    file: File,
}

impl ActiveVtWatch {
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(ffi::O_CLOEXEC)
            .open("/sys/class/tty/tty0/active")?;
        Ok(Self { file })
    }

    /// The VT on screen now (`ttyN`), read again from the start.
    pub fn active(&mut self) -> io::Result<u16> {
        use std::io::{Read, Seek, SeekFrom};
        self.file.seek(SeekFrom::Start(0))?;
        let mut text = [0u8; 16];
        let read = self.file.read(&mut text)?;
        std::str::from_utf8(&text[..read])
            .ok()
            .and_then(|text| text.trim().strip_prefix("tty"))
            .and_then(|number| number.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unreadable active VT"))
    }
}

impl std::os::fd::AsFd for ActiveVtWatch {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.file.as_fd()
    }
}

/// The controlling virtual terminal. While in graphics mode the kernel stops
/// drawing the text console, keyboard input stops reaching the TTY, and VT
/// switches are negotiated through `SIGUSR1` (release) and `SIGUSR2`
/// (acquire). Dropping the console restores text mode.
pub struct Console {
    file: File,
    number: u16,
    saved_keyboard_mode: Option<i32>,
    keep_graphics: bool,
}

impl Console {
    /// Opens `/dev/tty` and verifies it is a Linux VT (`/dev/ttyN`).
    pub fn open_controlling() -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(ffi::O_CLOEXEC | ffi::O_NOCTTY)
            .open("/dev/tty")?;
        // fstat on a `/dev/tty` descriptor reports `/dev/tty` itself (5:0),
        // so ask the kernel for the terminal it stands for.
        let mut device = 0u32;
        // SAFETY: `TIOCGDEV` writes one `unsigned int`.
        unsafe { ffi::ioctl_ptr(file.as_raw_fd(), TIOCGDEV, &mut device) }?;
        let (major, minor) = split_device(device);
        if major != TTY_MAJOR || !(1..=63).contains(&minor) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the controlling terminal is not a Linux virtual terminal",
            ));
        }
        Ok(Self {
            file,
            number: minor as u16,
            saved_keyboard_mode: None,
            keep_graphics: false,
        })
    }

    pub fn number(&self) -> u16 {
        self.number
    }

    pub fn enter_graphics(&mut self) -> io::Result<()> {
        let fd = self.file.as_raw_fd();
        if self.saved_keyboard_mode.is_none() {
            let mut mode = 0i32;
            // SAFETY: `KDGKBMODE` writes one `int`.
            unsafe { ffi::ioctl_ptr(fd, KDGKBMODE, &mut mode) }?;
            self.saved_keyboard_mode = Some(mode);
        }
        // SAFETY: `KDSKBMODE` takes the mode by value.
        unsafe { ffi::ioctl_int(fd, KDSKBMODE, K_OFF) }?;
        // SAFETY: `KDSETMODE` takes the mode by value.
        unsafe { ffi::ioctl_int(fd, KDSETMODE, KD_GRAPHICS) }?;
        let mut mode = VtMode {
            mode: VT_PROCESS,
            relsig: SIGUSR1,
            acqsig: SIGUSR2,
            ..VtMode::default()
        };
        // SAFETY: `VT_SETMODE` reads one `struct vt_mode`, which holds no pointer.
        unsafe { ffi::ioctl_ptr(fd, VT_SETMODE, &mut mode) }
    }

    pub fn acknowledge_release(&self) -> io::Result<()> {
        // SAFETY: `VT_RELDISP` takes its argument by value.
        unsafe { ffi::ioctl_int(self.file.as_raw_fd(), VT_RELDISP, 1) }
    }

    pub fn acknowledge_acquire(&self) -> io::Result<()> {
        // SAFETY: `VT_RELDISP` takes its argument by value.
        unsafe { ffi::ioctl_int(self.file.as_raw_fd(), VT_RELDISP, VT_ACKACQ) }
    }

    pub fn switch_to(&self, number: u16) -> io::Result<()> {
        // SAFETY: `VT_ACTIVATE` takes the VT number by value.
        unsafe { ffi::ioctl_int(self.file.as_raw_fd(), VT_ACTIVATE, usize::from(number)) }
    }

    /// Leaves the VT in `KD_GRAPHICS` when dropped (while still restoring
    /// `VT_AUTO` and the keyboard mode) so handing off to another compositor
    /// on the same VT does not flash the text console.
    pub fn keep_graphics_on_drop(&mut self) {
        self.keep_graphics = true;
    }

    /// Returns the VT to automatic switching, text mode (unless
    /// [`Self::keep_graphics_on_drop`] was called), and its original
    /// keyboard mode. Safe to call more than once.
    pub fn restore(&mut self) {
        let fd = self.file.as_raw_fd();
        let mut mode = VtMode {
            mode: VT_AUTO,
            ..VtMode::default()
        };
        // SAFETY: `VT_SETMODE` reads one `struct vt_mode`, which holds no pointer.
        let _ = unsafe { ffi::ioctl_ptr(fd, VT_SETMODE, &mut mode) };
        if !self.keep_graphics {
            // SAFETY: `KDSETMODE` takes the mode by value.
            let _ = unsafe { ffi::ioctl_int(fd, KDSETMODE, KD_TEXT) };
        }
        if let Some(saved) = self.saved_keyboard_mode.take() {
            // SAFETY: `KDSKBMODE` takes the mode by value.
            let _ = unsafe { ffi::ioctl_int(fd, KDSKBMODE, saved as usize) };
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.restore();
    }
}

/// The kernel's 32-bit `new_encode_dev` format as (major, minor).
fn split_device(device: u32) -> (u32, u32) {
    (
        (device & 0xfff00) >> 8,
        (device & 0xff) | ((device >> 12) & 0xfff00),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_kernel_device_numbers() {
        // tty2 is 4:2; /dev/pts/3 is 136:3; a large minor uses the high bits.
        assert_eq!(super::split_device(0x0402), (4, 2));
        assert_eq!(super::split_device(0x8803), (136, 3));
        assert_eq!(super::split_device(0x0010_0401), (4, 0x101));
    }

    #[test]
    fn vt_mode_matches_the_kernel_layout() {
        assert_eq!(std::mem::size_of::<super::VtMode>(), 8);
    }
}
