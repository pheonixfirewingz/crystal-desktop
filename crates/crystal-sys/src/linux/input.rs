//! Kernel evdev devices (`/dev/input/event*`).

use super::ffi::{self, IOC_READ, IOC_WRITE, ioc};
pub use super::libinput::InputSession;
use crate::input::{
    AbsRange, EV_LED, EV_SYN, KeyboardLeds, LED_CAPSL, LED_NUML, LED_SCROLLL, RawInputEvent,
    SYN_REPORT,
};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// `struct input_event`: the time as two `long`s (16 bytes on 64-bit
/// targets, 8 on 32-bit ones, where the kernel splits it so even time64
/// userspace sees two `long`s), then type, code and value.
const TIME_SIZE: usize = 2 * std::mem::size_of::<std::ffi::c_long>();
const EVENT_SIZE: usize = TIME_SIZE + 8;
const _: () = assert!(
    EVENT_SIZE
        == if cfg!(target_pointer_width = "64") {
            24
        } else {
            16
        }
);

/// Type, code and value of one `input_event` record.
fn decode_event(record: &[u8; EVENT_SIZE]) -> (u16, u16, i32) {
    let field = &record[TIME_SIZE..];
    (
        u16::from_ne_bytes([field[0], field[1]]),
        u16::from_ne_bytes([field[2], field[3]]),
        i32::from_ne_bytes([field[4], field[5], field[6], field[7]]),
    )
}

const fn eviocgbit(kind: u16, length: usize) -> usize {
    ioc(IOC_READ, b'E', 0x20 + kind as u8, length)
}
const fn eviocgabs(axis: u16) -> usize {
    ioc(
        IOC_READ,
        b'E',
        0x40 + axis as u8,
        std::mem::size_of::<AbsInfo>(),
    )
}
const EVIOCGNAME: usize = ioc(IOC_READ, b'E', 0x06, 256);
const EVIOCGPROP: usize = ioc(IOC_READ, b'E', 0x09, 8);
const EVIOCGRAB: usize = ioc(IOC_WRITE, b'E', 0x90, std::mem::size_of::<i32>());
const EVIOCREVOKE: usize = ioc(IOC_WRITE, b'E', 0x91, std::mem::size_of::<i32>());
/// The input subsystem's character-device major.
const INPUT_MAJOR: u64 = 13;

/// Opens `path` for a device broker: only `/dev/input/eventN`, never
/// through a symbolic link, and only an input character device, read and
/// write, nonblocking, close-on-exec.
pub fn open_seat_device(path: &Path) -> io::Result<OwnedFd> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let refused = || io::Error::new(io::ErrorKind::PermissionDenied, "not an evdev device node");
    let number = path
        .to_str()
        .and_then(|path| path.strip_prefix("/dev/input/event"))
        .ok_or_else(refused)?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(refused());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(ffi::O_CLOEXEC | ffi::O_NONBLOCK | ffi::O_NOFOLLOW | ffi::O_NOCTTY)
        .open(path)?;
    let metadata = file.metadata()?;
    let rdev = metadata.rdev();
    let major = ((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff);
    if !metadata.file_type().is_char_device() || major != INPUT_MAJOR {
        return Err(refused());
    }
    Ok(file.into())
}

/// Revokes the evdev open file behind `fd` (`EVIOCREVOKE`): every
/// descriptor of it, in any process, reads nothing more.
pub fn revoke_device(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: `EVIOCREVOKE` takes its argument (which must be 0) by value.
    unsafe { ffi::ioctl_int(fd.as_raw_fd(), EVIOCREVOKE, 0) }
}

#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// A nonblocking evdev device.
pub struct InputDevice {
    file: File,
}

impl Drop for InputDevice {
    fn drop(&mut self) {
        crate::input::broker::closed(self.file.as_raw_fd());
    }
}

impl InputDevice {
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(fd) = crate::input::broker::open(path) {
            return Ok(Self {
                file: File::from(fd?),
            });
        }
        let open = |write| {
            OpenOptions::new()
                .read(true)
                .write(write)
                .custom_flags(ffi::O_CLOEXEC | ffi::O_NONBLOCK)
                .open(path)
        };
        let file = match open(true) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => open(false)?,
            Err(error) => return Err(error),
        };
        Ok(Self { file })
    }

    fn bits(&self, request: usize, bytes: &mut [u8]) -> bool {
        // SAFETY: `bytes` is writable for the length encoded in `request`.
        unsafe {
            ffi::ioctl_raw(self.file.as_raw_fd(), request, bytes.as_mut_ptr() as usize).is_ok()
        }
    }

    pub fn name(&self) -> String {
        let mut name = [0u8; 256];
        if !self.bits(EVIOCGNAME, &mut name) {
            return String::new();
        }
        let end = name
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(name.len());
        String::from_utf8_lossy(&name[..end]).into_owned()
    }

    /// Reports whether the device emits `code` events of type `kind`
    /// (`kind == EV_SYN` checks event-type support for `code`).
    pub fn supports(&self, kind: u16, code: u16) -> bool {
        let mut bits = [0u8; 96];
        let length = if kind == 0 { 4 } else { bits.len() };
        if kind > 0x1f || usize::from(code / 8) >= length {
            return false;
        }
        self.bits(eviocgbit(kind, length), &mut bits[..length])
            && bits[usize::from(code / 8)] & (1 << (code % 8)) != 0
    }

    pub fn has_property(&self, property: u16) -> bool {
        let mut bits = [0u8; 8];
        usize::from(property / 8) < bits.len()
            && self.bits(EVIOCGPROP, &mut bits)
            && bits[usize::from(property / 8)] & (1 << (property % 8)) != 0
    }

    pub fn abs_range(&self, axis: u16) -> Option<AbsRange> {
        let mut info = AbsInfo::default();
        // SAFETY: `EVIOCGABS` writes one `input_absinfo`, which holds no pointer.
        if axis > 0x3f
            || unsafe { ffi::ioctl_ptr(self.file.as_raw_fd(), eviocgabs(axis), &mut info) }.is_err()
        {
            return None;
        }
        Some(AbsRange {
            minimum: info.minimum,
            maximum: info.maximum,
            resolution: info.resolution,
        })
    }

    /// Takes (or releases) exclusive delivery so the text console and other
    /// readers stop seeing this device's events.
    pub fn grab(&self, exclusive: bool) -> io::Result<()> {
        // SAFETY: `EVIOCGRAB` takes its argument (grab or release) by value.
        unsafe { ffi::ioctl_int(self.file.as_raw_fd(), EVIOCGRAB, usize::from(exclusive)) }
    }

    /// Updates keyboard indicator LEDs (Caps Lock, Num Lock, Scroll Lock) on
    /// devices that support `EV_LED`.
    pub fn set_leds(&mut self, leds: KeyboardLeds) -> io::Result<()> {
        if !self.supports(EV_SYN, EV_LED) {
            return Ok(());
        }
        let buffer = encode_led_events(leds);
        self.file.write_all(&buffer)
    }

    /// Appends every queued event to `out` without blocking. A removed
    /// device reports an error so the caller can drop it.
    pub fn read(&mut self, out: &mut Vec<RawInputEvent>) -> io::Result<()> {
        let mut buffer = [0u8; EVENT_SIZE * 64];
        loop {
            let count = match self.file.read(&mut buffer) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "input device closed",
                    ));
                }
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let (records, _) = buffer[..count].as_chunks::<EVENT_SIZE>();
            for record in records {
                let (kind, code, value) = decode_event(record);
                out.push(RawInputEvent { kind, code, value });
            }
        }
    }
}

impl AsFd for InputDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

fn encode_led_events(leds: KeyboardLeds) -> [u8; EVENT_SIZE * 4] {
    let mut buffer = [0u8; EVENT_SIZE * 4];
    let events = [
        (EV_LED, LED_NUML, i32::from(leds.num_lock)),
        (EV_LED, LED_CAPSL, i32::from(leds.caps_lock)),
        (EV_LED, LED_SCROLLL, i32::from(leds.scroll_lock)),
        (EV_SYN, SYN_REPORT, 0),
    ];
    for (slot, (kind, code, value)) in buffer.chunks_exact_mut(EVENT_SIZE).zip(events) {
        slot[TIME_SIZE..TIME_SIZE + 2].copy_from_slice(&kind.to_ne_bytes());
        slot[TIME_SIZE + 2..TIME_SIZE + 4].copy_from_slice(&code.to_ne_bytes());
        slot[TIME_SIZE + 4..EVENT_SIZE].copy_from_slice(&value.to_ne_bytes());
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_broker_opens_only_evdev_nodes() {
        for path in [
            "/dev/null",
            "/dev/input/mice",
            "/dev/input/event",
            "/dev/input/event1/../../null",
            "/dev/input/by-id/x",
            "relative/event0",
        ] {
            let error = open_seat_device(Path::new(path)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{path}");
        }
        // A symbolic link named like an event node is not followed.
        let dir = std::env::temp_dir().join(format!("crystal-evdev-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("event0");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        assert!(open_seat_device(&link).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ioctl_requests_match_linux_headers() {
        assert_eq!(EVIOCGRAB, 0x4004_4590);
        assert_eq!(EVIOCREVOKE, 0x4004_4591);
        assert_eq!(eviocgabs(0), 0x8018_4540);
        assert_eq!(eviocgbit(1, 96), 0x8060_4521);
        assert_eq!(EVIOCGPROP, 0x8008_4509);
    }

    #[test]
    fn encodes_evdev_led_events() {
        let bytes = encode_led_events(KeyboardLeds {
            num_lock: false,
            caps_lock: true,
            scroll_lock: false,
        });
        let (records, rest) = bytes.as_chunks::<EVENT_SIZE>();
        assert!(rest.is_empty(), "{} trailing bytes", rest.len());
        let decoded: Vec<(u16, u16, i32)> = records.iter().map(decode_event).collect();
        assert_eq!(
            decoded,
            vec![
                (EV_LED, LED_NUML, 0),
                (EV_LED, LED_CAPSL, 1),
                (EV_LED, LED_SCROLLL, 0),
                (EV_SYN, SYN_REPORT, 0),
            ]
        );
    }
}
