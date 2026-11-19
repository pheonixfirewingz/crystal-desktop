//! Direct DRM/KMS + evdev backend: Crystal as the session on a Linux VT.
//!
//! Start `crystal-comp --backend drm` from a text-console login. The user
//! needs access to `/dev/dri/card*` (the `video` group or a logind seat ACL)
//! and `/dev/input/event*` (the `input` group). No root, seatd, or logind
//! API is used.
//!
//! Energy rules this backend follows:
//! - it sleeps in `poll` on the DRM, evdev, signal, and hotplug descriptors;
//! - frames are paced by page-flip completion and only damaged rows are
//!   copied into scan-out memory;
//! - after an idle timeout the CRTC is switched off (panel and backlight
//!   power down) and no frames are produced until input arrives;
//! - while another VT is active the backend releases the display and drops
//!   all input, so Crystal and its clients stop drawing entirely.

mod input;
pub mod keymap;

use crate::desktop::{Backend, InputEvent, Keymap};
use crystal_renderer::Rect;
use crystal_sys::drm::{Card, CrtcState, Framebuffer, Output};
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::signal::{Signal, SignalStream};
use crystal_sys::vt::Console;
use crystal_sys::watch::DirectoryWatcher;
use input::{Device, Frame};
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const INPUT_DIRECTORY: &str = "/dev/input";
const KEY_F1: u16 = 59;
const KEY_F10: u16 = 68;
const KEY_F11: u16 = 87;
const KEY_F12: u16 = 88;

/// Direct-session options.
#[derive(Clone, Debug)]
pub struct DrmOptions {
    /// DRM primary node; `None` picks the first card with a connected output.
    pub device: Option<PathBuf>,
    /// Switch the display off after this much inactivity.
    pub idle_blank: Option<Duration>,
}

impl Default for DrmOptions {
    fn default() -> Self {
        Self {
            device: None,
            idle_blank: Some(Duration::from_secs(300)),
        }
    }
}

pub struct DrmBackend {
    card: Card,
    output: Output,
    saved_crtc: Option<CrtcState>,
    framebuffers: [Option<Framebuffer>; 2],
    /// Index of the framebuffer currently on screen.
    front: usize,
    /// Damage of the frame shown before the current one; the back buffer
    /// still holds that frame and must catch up on it.
    previous_damage: Vec<Rect>,
    flip_pending: bool,
    pixels: Vec<u32>,
    console: Console,
    signals: SignalStream,
    input_watcher: Option<DirectoryWatcher>,
    devices: Vec<Device>,
    events: VecDeque<InputEvent>,
    keymap: Option<Keymap>,
    modifiers: keymap::Modifiers,
    pressed_keys: BTreeSet<u16>,
    pointer: (f64, f64),
    last_typing: Option<Instant>,
    session_active: bool,
    blanked: bool,
    idle_blank: Option<Duration>,
    last_activity: Instant,
    started: Instant,
}

impl DrmBackend {
    /// Takes over the controlling VT and the display. Must run before any
    /// other thread starts: it blocks the session signals process-wide.
    pub fn open(options: &DrmOptions) -> io::Result<Self> {
        let signals = SignalStream::new(&[
            Signal::Hangup,
            Signal::Interrupt,
            Signal::Terminate,
            Signal::User1,
            Signal::User2,
        ])?;
        let mut console = Console::open_controlling().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("the DRM backend must start from a Linux text-console (VT) login: {error}"),
            )
        })?;
        let (card, output) = open_card(options.device.as_deref())?;
        let saved_crtc = card.save_crtc(&output).ok();
        let framebuffers = [
            Some(card.create_framebuffer(output.width, output.height)?),
            Some(card.create_framebuffer(output.width, output.height)?),
        ];
        console.enter_graphics()?;
        let mut backend = Self {
            pixels: vec![0; output.width as usize * output.height as usize],
            pointer: (
                f64::from(output.width) / 2.0,
                f64::from(output.height) / 2.0,
            ),
            card,
            output,
            saved_crtc,
            framebuffers,
            front: 0,
            previous_damage: Vec::new(),
            flip_pending: false,
            console,
            signals,
            input_watcher: DirectoryWatcher::new(Path::new(INPUT_DIRECTORY)).ok(),
            devices: Vec::new(),
            events: VecDeque::new(),
            keymap: Some(builtin_keymap()?),
            modifiers: keymap::Modifiers::default(),
            pressed_keys: BTreeSet::new(),
            last_typing: None,
            session_active: true,
            blanked: false,
            idle_blank: options.idle_blank.filter(|timeout| !timeout.is_zero()),
            last_activity: Instant::now(),
            started: Instant::now(),
        };
        backend.show_front()?;
        backend.rescan_devices();
        if backend.devices.is_empty() {
            eprintln!(
                "crystal-drm: no readable keyboard or pointer under {INPUT_DIRECTORY}; \
                 add the user to the `input` group"
            );
        }
        // Clients implement repeat themselves; 25 Hz after 600 ms.
        backend.events.push_back(InputEvent::RepeatInfo {
            rate: 25,
            delay_ms: 600,
        });
        Ok(backend)
    }

    pub fn output(&self) -> &Output {
        &self.output
    }

    fn show_front(&mut self) -> io::Result<()> {
        let framebuffer = self.framebuffers[self.front].as_ref();
        self.card.set_crtc(&self.output, framebuffer)
    }

    fn rescan_devices(&mut self) {
        let Ok(entries) = std::fs::read_dir(INPUT_DIRECTORY) else {
            return;
        };
        let mut paths = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("event"))
            })
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            if self.devices.iter().any(|device| device.path == path) {
                continue;
            }
            if let Some(device) = Device::open(&path) {
                eprintln!(
                    "crystal-drm: {} {:?} ({})",
                    path.display(),
                    device.kind,
                    device.device.name()
                );
                self.devices.push(device);
            }
        }
    }

    fn handle_signals(&mut self) -> io::Result<()> {
        while let Some(signal) = self.signals.read()? {
            match signal {
                Signal::User1 => self.release_session()?,
                Signal::User2 => self.acquire_session()?,
                Signal::Hangup | Signal::Interrupt | Signal::Terminate => {
                    self.events.push_back(InputEvent::Close);
                }
            }
        }
        Ok(())
    }

    /// Another VT asked for the display: let it go and stop all input.
    fn release_session(&mut self) -> io::Result<()> {
        self.release_held_input();
        self.session_active = false;
        self.flip_pending = false;
        let _ = self.card.set_master(false);
        self.console.acknowledge_release()
    }

    fn acquire_session(&mut self) -> io::Result<()> {
        self.console.acknowledge_acquire()?;
        self.card.set_master(true)?;
        self.session_active = true;
        self.flip_pending = false;
        self.blanked = false;
        self.last_activity = Instant::now();
        // Discard input that arrived for the other session.
        let mut discard = Vec::new();
        let mut frame = Frame::default();
        for device in &mut self.devices {
            let _ = device.read(&mut discard, &mut frame, None, Instant::now());
        }
        self.show_front()
    }

    /// Sends releases for every held key so clients never see stuck keys.
    fn release_held_input(&mut self) {
        for key in std::mem::take(&mut self.pressed_keys) {
            self.events.push_back(InputEvent::Key {
                key: u32::from(key),
                pressed: false,
            });
        }
        self.modifiers.release_all();
        self.push_modifiers();
    }

    fn push_modifiers(&mut self) {
        self.events.push_back(InputEvent::Modifiers {
            depressed: self.modifiers.depressed(),
            latched: 0,
            locked: self.modifiers.locked(),
            group: 0,
        });
    }

    fn read_input(&mut self) {
        let now = Instant::now();
        let mut keys = Vec::new();
        let mut frame = Frame::default();
        let mut index = 0;
        while index < self.devices.len() {
            let device = &mut self.devices[index];
            if let Err(error) = device.read(&mut keys, &mut frame, self.last_typing, now) {
                eprintln!(
                    "crystal-drm: input device {} removed: {error}",
                    device.path.display()
                );
                self.devices.remove(index);
            } else {
                index += 1;
            }
        }
        if !self.session_active {
            return;
        }
        let active = !keys.is_empty() || !frame.events.is_empty() || frame.motion != (0.0, 0.0);
        if active {
            self.last_activity = now;
            if self.blanked {
                self.blanked = false;
                let _ = self.show_front();
            }
        }
        for (key, pressed) in keys {
            self.key(key, pressed, now);
        }
        if frame.motion != (0.0, 0.0) {
            let max_x = f64::from(self.output.width.saturating_sub(1));
            let max_y = f64::from(self.output.height.saturating_sub(1));
            self.pointer = (
                (self.pointer.0 + frame.motion.0).clamp(0.0, max_x),
                (self.pointer.1 + frame.motion.1).clamp(0.0, max_y),
            );
            self.events.push_back(InputEvent::PointerMotion {
                x: self.pointer.0,
                y: self.pointer.1,
            });
        }
        self.events.extend(frame.events);
    }

    fn key(&mut self, key: u16, pressed: bool, now: Instant) {
        if pressed
            && self.modifiers.control_alt()
            && let Some(vt) = vt_for_key(key)
        {
            // Ctrl+Alt+Fn switches VTs and is never seen by clients.
            if let Err(error) = self.console.switch_to(vt) {
                eprintln!("crystal-drm: VT switch to {vt} failed: {error}");
            }
            return;
        }
        if pressed {
            if !self.pressed_keys.insert(key) {
                return;
            }
        } else if !self.pressed_keys.remove(&key) {
            return;
        }
        let modifier_changed = self.modifiers.update(key, pressed);
        if pressed && !modifier_changed {
            self.last_typing = Some(now);
        }
        self.events.push_back(InputEvent::Key {
            key: u32::from(key),
            pressed,
        });
        if modifier_changed {
            self.push_modifiers();
        }
    }

    fn check_idle(&mut self) {
        if let Some(timeout) = self.idle_blank
            && self.session_active
            && !self.blanked
            && self.last_activity.elapsed() >= timeout
            && self.card.set_crtc(&self.output, None).is_ok()
        {
            self.blanked = true;
            self.flip_pending = false;
        }
    }

    /// Copies the damaged rows into the back buffer and queues a flip.
    fn scan_out(&mut self, damage: &[Rect]) -> io::Result<()> {
        let back = 1 - self.front;
        let width = self.output.width as usize;
        let height = self.output.height as usize;
        let Some(framebuffer) = self.framebuffers[back].as_mut() else {
            return Ok(());
        };
        let pitch = framebuffer.pitch() as usize;
        let bytes = framebuffer.bytes_mut();
        for rect in self.previous_damage.iter().chain(damage) {
            let x0 = (rect.x.max(0) as usize).min(width);
            let x1 = ((rect.x + rect.width as i32).max(0) as usize).min(width);
            let y0 = (rect.y.max(0) as usize).min(height);
            let y1 = ((rect.y + rect.height as i32).max(0) as usize).min(height);
            for y in y0..y1 {
                let source = &self.pixels[y * width + x0..y * width + x1];
                let target = &mut bytes[y * pitch + x0 * 4..y * pitch + x1 * 4];
                for (target, pixel) in target.chunks_exact_mut(4).zip(source) {
                    target.copy_from_slice(&pixel.to_ne_bytes());
                }
            }
        }
        self.previous_damage = damage.to_vec();
        let framebuffer = self.framebuffers[back].as_ref().expect("checked above");
        match self.card.page_flip(&self.output, framebuffer) {
            Ok(()) => {
                self.flip_pending = true;
                self.front = back;
                Ok(())
            }
            // Lost DRM master mid-switch: the frame is simply not shown.
            Err(error) if error.raw_os_error() == Some(13) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl Drop for DrmBackend {
    fn drop(&mut self) {
        for framebuffer in &mut self.framebuffers {
            if let Some(framebuffer) = framebuffer.take() {
                self.card.destroy_framebuffer(framebuffer);
            }
        }
        if self.session_active
            && let Some(saved) = self.saved_crtc.as_ref()
        {
            let _ = self.card.restore_crtc(saved);
        }
        // `console` drops after this, returning the VT to text mode.
    }
}

impl Backend for DrmBackend {
    fn size(&self) -> (u32, u32) {
        (self.output.width, self.output.height)
    }

    fn resize(&mut self, _: u32, _: u32) -> io::Result<()> {
        // The mode is fixed for the session.
        Ok(())
    }

    fn framebuffer(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    fn present(&mut self, damage: &[Rect], _: Duration) -> io::Result<()> {
        if !self.session_active || self.blanked {
            return Ok(());
        }
        self.scan_out(damage)
    }

    fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
        if self.events.is_empty() {
            self.handle_signals()?;
            if self.card.read_flip_events()? > 0 {
                self.flip_pending = false;
            }
            if let Some(watcher) = self.input_watcher.as_mut()
                && watcher.changed()?
            {
                self.rescan_devices();
            }
            self.read_input();
            self.check_idle();
        }
        Ok(self.events.pop_front())
    }

    fn wait_fds(&self) -> Vec<BorrowedFd<'_>> {
        let mut fds = vec![self.card.as_fd(), self.signals.as_fd()];
        if let Some(watcher) = &self.input_watcher {
            fds.push(watcher.as_fd());
        }
        // Inactive sessions leave input queued in the kernel (it is discarded
        // on reacquire) instead of waking for another session's typing.
        if self.session_active {
            fds.extend(self.devices.iter().map(|device| device.device.as_fd()));
        }
        fds
    }

    fn wake_timeout(&self) -> Option<Duration> {
        let timeout = self.idle_blank?;
        (self.session_active && !self.blanked)
            .then(|| timeout.saturating_sub(self.last_activity.elapsed()))
    }

    fn has_buffered_work(&self) -> bool {
        !self.events.is_empty()
    }

    fn frame_pending(&self) -> bool {
        self.flip_pending
    }

    fn output_active(&self) -> bool {
        self.session_active && !self.blanked
    }

    fn take_keymap(&mut self) -> Option<Keymap> {
        self.keymap.take()
    }

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn buffer_age(&self) -> u32 {
        2
    }
}

fn vt_for_key(key: u16) -> Option<u16> {
    match key {
        KEY_F1..=KEY_F10 => Some(key - KEY_F1 + 1),
        KEY_F11 => Some(11),
        KEY_F12 => Some(12),
        _ => None,
    }
}

fn open_card(device: Option<&Path>) -> io::Result<(Card, Output)> {
    let candidates = match device {
        Some(path) => vec![path.to_path_buf()],
        None => (0..8)
            .map(|index| PathBuf::from(format!("/dev/dri/card{index}")))
            .filter(|path| path.exists())
            .collect(),
    };
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no DRM card under /dev/dri");
    for path in candidates {
        let card = match Card::open(&path) {
            Ok(card) => card,
            Err(error) => {
                last_error = io::Error::new(error.kind(), format!("{}: {error}", path.display()));
                continue;
            }
        };
        match card.outputs() {
            Ok(outputs) if !outputs.is_empty() => {
                let output = outputs.into_iter().next().expect("checked non-empty");
                eprintln!(
                    "crystal-drm: {} {}x{}@{}Hz{}",
                    path.display(),
                    output.width,
                    output.height,
                    output.refresh_hz,
                    if output.internal {
                        " (built-in panel)"
                    } else {
                        ""
                    }
                );
                return Ok((card, output));
            }
            Ok(_) => {
                last_error = io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{}: no connected display", path.display()),
                );
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn builtin_keymap() -> io::Result<Keymap> {
    let text = keymap::us_keymap();
    let mut file = crystal_sys::shm::memfd("crystal-keymap")?;
    file.write_all(text.as_bytes())?;
    Ok(Keymap {
        format: 1,
        size: text.len() as u32,
        fd: file.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_keys_map_to_virtual_terminals() {
        assert_eq!(vt_for_key(KEY_F1), Some(1));
        assert_eq!(vt_for_key(KEY_F10), Some(10));
        assert_eq!(vt_for_key(KEY_F12), Some(12));
        assert_eq!(vt_for_key(30), None);
    }

    #[test]
    fn builtin_keymap_is_shareable() {
        let keymap = builtin_keymap().unwrap();
        assert_eq!(keymap.format, 1);
        assert!(keymap.size > 1000);
    }
}
