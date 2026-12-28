//! Direct Linux kernel ALSA control interface (`/dev/snd/controlC*`).
//!
//! Uses raw kernel `SNDRV_CTL_IOCTL_*` ioctls via direct syscalls so Crystal
//! can read/set volume, mute, and subscribe to mixer events on bare Linux
//! systems with neither PipeWire nor PulseAudio nor `libasound`.

use super::ffi;
use crate::alsa::MixerCard;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;

const SNDRV_CTL_IOCTL_CARD_INFO: usize = 0x8178_5501;
const SNDRV_CTL_IOCTL_ELEM_LIST: usize = 0xc050_5510;
const SNDRV_CTL_IOCTL_ELEM_INFO: usize = 0xc110_5511;
const SNDRV_CTL_IOCTL_ELEM_READ: usize = 0xc4c8_5512;
const SNDRV_CTL_IOCTL_ELEM_WRITE: usize = 0xc4c8_5513;
const SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS: usize = 0xc004_5516;

const SNDRV_CTL_ELEM_IFACE_MIXER: i32 = 2;
const SNDRV_CTL_ELEM_TYPE_BOOLEAN: i32 = 1;
const SNDRV_CTL_ELEM_TYPE_INTEGER: i32 = 2;

const MAX_CARDS: u32 = 8;
const MAX_ELEMS: usize = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct ElemId {
    numid: u32,
    iface: i32,
    device: u32,
    subdevice: u32,
    name: [u8; 44],
    index: u32,
}

impl ElemId {
    const fn zeroed() -> Self {
        Self {
            numid: 0,
            iface: 0,
            device: 0,
            subdevice: 0,
            name: [0; 44],
            index: 0,
        }
    }

    fn name_str(&self) -> &str {
        let end = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        std::str::from_utf8(&self.name[..end]).unwrap_or("")
    }
}

#[repr(C)]
struct CardInfo {
    raw: [u8; 376],
}

impl CardInfo {
    fn zeroed() -> Self {
        Self { raw: [0; 376] }
    }

    fn cstr_at(&self, offset: usize, len: usize) -> String {
        let slice = &self.raw[offset..offset + len];
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        String::from_utf8_lossy(&slice[..end]).into_owned()
    }

    fn id(&self) -> String {
        self.cstr_at(8, 16)
    }

    fn name(&self) -> String {
        self.cstr_at(40, 32)
    }
}

#[repr(C)]
struct ElemList {
    offset: u32,
    space: u32,
    used: u32,
    count: u32,
    pids: *mut ElemId,
    reserved: [u8; 56],
}

#[repr(C)]
struct ElemInfo {
    id: ElemId,
    elem_type: i32,
    access: u32,
    count: u32,
    owner: i32,
    min: i64,
    max: i64,
    step: i64,
    _rest: [u8; 168],
}

impl ElemInfo {
    fn for_id(id: ElemId) -> Self {
        Self {
            id,
            elem_type: 0,
            access: 0,
            count: 0,
            owner: 0,
            min: 0,
            max: 0,
            step: 0,
            _rest: [0; 168],
        }
    }
}

#[repr(C)]
struct ElemValue {
    id: ElemId,
    indirect: u32,
    _pad: u32,
    values: [i64; 128],
    _reserved: [u8; 128],
}

impl ElemValue {
    fn for_id(id: ElemId) -> Self {
        Self {
            id,
            indirect: 0,
            _pad: 0,
            values: [0; 128],
            _reserved: [0; 128],
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<ElemId>() == 64);
    assert!(std::mem::size_of::<CardInfo>() == 376);
    assert!(std::mem::size_of::<ElemList>() == 80);
    assert!(std::mem::size_of::<ElemInfo>() == 272);
    assert!(std::mem::size_of::<ElemValue>() == 1224);
};

fn open_control(card: u32, write: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(ffi::O_CLOEXEC | ffi::O_NONBLOCK)
        .open(format!("/dev/snd/controlC{card}"))
}

fn list_mixer_elems(fd: i32) -> io::Result<Vec<ElemId>> {
    let mut probe = ElemList {
        offset: 0,
        space: 0,
        used: 0,
        count: 0,
        pids: std::ptr::null_mut(),
        reserved: [0; 56],
    };
    // SAFETY: `ELEM_LIST` reads and writes one `snd_ctl_elem_list`; with `space` 0 and `pids` null
    // the kernel only fills the count.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_LIST, &mut probe) }?;
    let total = (probe.count as usize).min(MAX_ELEMS);
    if total == 0 {
        return Ok(Vec::new());
    }
    let mut ids = vec![ElemId::zeroed(); total];
    let mut query = ElemList {
        offset: 0,
        space: total as u32,
        used: 0,
        count: 0,
        pids: ids.as_mut_ptr(),
        reserved: [0; 56],
    };
    // SAFETY: `query` is a `snd_ctl_elem_list` whose `pids` points to a vector of `space` ids; the
    // kernel writes at most that many.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_LIST, &mut query) }?;
    ids.truncate(query.used as usize);
    ids.retain(|id| id.iface == SNDRV_CTL_ELEM_IFACE_MIXER);
    Ok(ids)
}

fn pick_elem(elems: &[ElemId], preferred: &[&str], suffix: &str) -> Option<ElemId> {
    for &wanted in preferred {
        if let Some(id) = elems.iter().find(|id| id.name_str() == wanted) {
            return Some(*id);
        }
    }
    elems
        .iter()
        .find(|id| id.name_str().ends_with(suffix))
        .copied()
}

fn read_volume_percent(fd: i32, id: ElemId) -> Option<u32> {
    let mut info = ElemInfo::for_id(id);
    // SAFETY: `ELEM_INFO` reads and writes one `snd_ctl_elem_info` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_INFO, &mut info) }.ok()?;
    if info.elem_type != SNDRV_CTL_ELEM_TYPE_INTEGER || info.count == 0 || info.max <= info.min {
        return None;
    }
    let mut val = ElemValue::for_id(id);
    // SAFETY: `ELEM_READ` reads and writes one `snd_ctl_elem_value` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_READ, &mut val) }.ok()?;
    let channels = (info.count as usize).min(128);
    Some(volume_percent(&val.values[..channels], info.min, info.max))
}

/// The loudest channel's level as a percentage of `min..=max` (`min <
/// max`). In `i128`, so no range a driver reports can overflow.
fn volume_percent(channels: &[i64], min: i64, max: i64) -> u32 {
    let loudest = channels
        .iter()
        .copied()
        .max()
        .unwrap_or(min)
        .clamp(min, max);
    let span = i128::from(max) - i128::from(min);
    let pos = i128::from(loudest) - i128::from(min);
    ((pos * 100 + span / 2) / span) as u32
}

/// Sets `channels` so the loudest is at `percent` of `min..=max` and the
/// others keep their level relative to it (the balance).
fn scale_channels(channels: &mut [i64], min: i64, max: i64, percent: u32) {
    // Levels above `min` fit in `u128` (at most 2^64 - 1), and so do their
    // products.
    let span = (i128::from(max) - i128::from(min)) as u128;
    let target = (span * u128::from(percent.min(100)) + 50) / 100;
    let level = |value: i64| (i128::from(value.clamp(min, max)) - i128::from(min)) as u128;
    let loudest = channels
        .iter()
        .map(|&value| level(value))
        .max()
        .unwrap_or(0);
    for slot in channels.iter_mut() {
        // All silent: every channel gets the new level.
        let scaled = (level(*slot) * target + loudest / 2)
            .checked_div(loudest)
            .unwrap_or(target);
        // At most `span` above `min`, so back within `i64`.
        *slot = (i128::from(min) + scaled as i128) as i64;
    }
}

fn read_muted(fd: i32, id: ElemId) -> Option<bool> {
    let mut info = ElemInfo::for_id(id);
    // SAFETY: `ELEM_INFO` reads and writes one `snd_ctl_elem_info` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_INFO, &mut info) }.ok()?;
    if info.elem_type != SNDRV_CTL_ELEM_TYPE_BOOLEAN || info.count == 0 {
        return None;
    }
    let mut val = ElemValue::for_id(id);
    // SAFETY: `ELEM_READ` reads and writes one `snd_ctl_elem_value` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_READ, &mut val) }.ok()?;
    let channels = (info.count as usize).min(128);
    Some(val.values[..channels].iter().all(|&v| v == 0))
}

fn write_volume_percent(fd: i32, id: ElemId, percent: u32) -> io::Result<()> {
    let mut info = ElemInfo::for_id(id);
    // SAFETY: `ELEM_INFO` reads and writes one `snd_ctl_elem_info` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_INFO, &mut info) }?;
    if info.elem_type != SNDRV_CTL_ELEM_TYPE_INTEGER || info.count == 0 || info.max <= info.min {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not an integer volume control",
        ));
    }
    let mut val = ElemValue::for_id(id);
    // SAFETY: `ELEM_READ` reads and writes one `snd_ctl_elem_value` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_READ, &mut val) }?;
    let channels = (info.count as usize).min(128);
    scale_channels(&mut val.values[..channels], info.min, info.max, percent);
    // SAFETY: `ELEM_WRITE` reads and writes one `snd_ctl_elem_value` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_WRITE, &mut val) }
}

fn write_muted(fd: i32, id: ElemId, muted: bool) -> io::Result<()> {
    let mut info = ElemInfo::for_id(id);
    // SAFETY: `ELEM_INFO` reads and writes one `snd_ctl_elem_info` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_INFO, &mut info) }?;
    if info.elem_type != SNDRV_CTL_ELEM_TYPE_BOOLEAN || info.count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not a boolean mute control",
        ));
    }
    let mut val = ElemValue::for_id(id);
    let channels = (info.count as usize).min(128);
    let switch = i64::from(!muted);
    for slot in &mut val.values[..channels] {
        *slot = switch;
    }
    // SAFETY: `ELEM_WRITE` reads and writes one `snd_ctl_elem_value` (size checked above), which
    // holds no pointer.
    unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_ELEM_WRITE, &mut val) }
}

const PLAYBACK_VOLUMES: &[&str] = &[
    "Master Playback Volume",
    "PCM Playback Volume",
    "Headphone Playback Volume",
    "Speaker Playback Volume",
];
const PLAYBACK_SWITCHES: &[&str] = &[
    "Master Playback Switch",
    "PCM Playback Switch",
    "Headphone Playback Switch",
    "Speaker Playback Switch",
];
const CAPTURE_VOLUMES: &[&str] = &["Capture Volume", "Mic Capture Volume"];
const CAPTURE_SWITCHES: &[&str] = &["Capture Switch", "Mic Capture Switch"];

/// Enumerates ALSA sound cards and their primary playback/capture mixer state.
pub fn cards() -> io::Result<Vec<MixerCard>> {
    let mut out = Vec::new();
    for card in 0..MAX_CARDS {
        let Ok(file) = open_control(card, false) else {
            continue;
        };
        let fd = file.as_raw_fd();
        let mut info = CardInfo::zeroed();
        // SAFETY: `CARD_INFO` writes one `snd_ctl_card_info` (size checked above), which holds no
        // pointer.
        if unsafe { ffi::ioctl_ptr(fd, SNDRV_CTL_IOCTL_CARD_INFO, &mut info) }.is_err() {
            continue;
        }
        let elems = list_mixer_elems(fd).unwrap_or_default();
        let pb_vol = pick_elem(&elems, PLAYBACK_VOLUMES, "Playback Volume")
            .and_then(|id| read_volume_percent(fd, id));
        let pb_mute = pick_elem(&elems, PLAYBACK_SWITCHES, "Playback Switch")
            .and_then(|id| read_muted(fd, id));
        let cap_vol = pick_elem(&elems, CAPTURE_VOLUMES, "Capture Volume")
            .and_then(|id| read_volume_percent(fd, id));
        let cap_mute =
            pick_elem(&elems, CAPTURE_SWITCHES, "Capture Switch").and_then(|id| read_muted(fd, id));
        let id = info.id();
        let name = info.name();
        out.push(MixerCard {
            card,
            name: if id.is_empty() {
                format!("card{card}")
            } else {
                id
            },
            description: if name.is_empty() {
                format!("ALSA Card {card}")
            } else {
                name
            },
            has_playback: pb_vol.is_some() || pb_mute.is_some(),
            playback_percent: pb_vol.unwrap_or(100),
            playback_muted: pb_mute.unwrap_or(false),
            has_capture: cap_vol.is_some() || cap_mute.is_some(),
            capture_percent: cap_vol.unwrap_or(100),
            capture_muted: cap_mute.unwrap_or(false),
        });
    }
    if out.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no ALSA control devices found",
        ));
    }
    Ok(out)
}

/// Opens `card` for writing and gives `write` its first mixer element
/// among `preferred` (or else named `* {suffix}`).
fn write_elem(
    card: u32,
    preferred: &[&str],
    suffix: &str,
    write: impl FnOnce(i32, ElemId) -> io::Result<()>,
) -> io::Result<()> {
    let file = open_control(card, true)?;
    let fd = file.as_raw_fd();
    let elems = list_mixer_elems(fd)?;
    let id = pick_elem(&elems, preferred, suffix).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("no ALSA {}", suffix.to_lowercase()),
        )
    })?;
    write(fd, id)
}

pub fn set_playback_volume(card: u32, percent: u32) -> io::Result<()> {
    write_elem(card, PLAYBACK_VOLUMES, "Playback Volume", |fd, id| {
        write_volume_percent(fd, id, percent)
    })
}

pub fn set_playback_muted(card: u32, muted: bool) -> io::Result<()> {
    write_elem(card, PLAYBACK_SWITCHES, "Playback Switch", |fd, id| {
        write_muted(fd, id, muted)
    })
}

pub fn set_capture_volume(card: u32, percent: u32) -> io::Result<()> {
    write_elem(card, CAPTURE_VOLUMES, "Capture Volume", |fd, id| {
        write_volume_percent(fd, id, percent)
    })
}

pub fn set_capture_muted(card: u32, muted: bool) -> io::Result<()> {
    write_elem(card, CAPTURE_SWITCHES, "Capture Switch", |fd, id| {
        write_muted(fd, id, muted)
    })
}

/// Pollable ALSA control event subscription (`SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS`).
pub struct ControlMonitor {
    file: File,
}

impl ControlMonitor {
    pub fn open(card: u32) -> io::Result<Self> {
        let file = open_control(card, false)?;
        let mut subscribe: i32 = 1;
        // SAFETY: `SUBSCRIBE_EVENTS` reads and writes one `int`.
        unsafe {
            ffi::ioctl_ptr(
                file.as_raw_fd(),
                SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS,
                &mut subscribe,
            )
        }?;
        Ok(Self { file })
    }

    pub fn drain(&mut self) -> io::Result<bool> {
        // `struct snd_ctl_event` is 72 bytes.
        let mut buf = [0u8; 72 * 8];
        let mut changed = false;
        loop {
            match self.file.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => changed = true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(changed)
    }
}

impl AsFd for ControlMonitor {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn volume_keeps_the_balance_and_survives_extreme_ranges() {
        let mut channels = [100, 50];
        super::scale_channels(&mut channels, 0, 100, 40);
        assert_eq!(channels, [40, 20]);
        assert_eq!(super::volume_percent(&channels, 0, 100), 40);
        let mut silent = [0, 0];
        super::scale_channels(&mut silent, 0, 100, 30);
        assert_eq!(silent, [30, 30]);
        let (min, max) = (i64::MIN, i64::MAX);
        let mut wide = [max, 0];
        super::scale_channels(&mut wide, min, max, 100);
        assert_eq!(wide[0], max);
        assert_eq!(super::volume_percent(&wide, min, max), 100);
        assert_eq!(super::volume_percent(&[min], min, max), 0);
        super::scale_channels(&mut wide, min, max, 0);
        assert_eq!(wide, [min, min]);
    }

    use super::*;

    #[test]
    fn alsa_cards_probe_when_control_device_exists() {
        if !std::path::Path::new("/dev/snd/controlC0").exists() {
            return;
        }
        let list = cards().expect("ALSA controlC0 should enumerate");
        assert!(!list.is_empty());
        let mut mon = ControlMonitor::open(list[0].card).expect("ALSA monitor should subscribe");
        assert!(!mon.drain().unwrap());
    }
}
