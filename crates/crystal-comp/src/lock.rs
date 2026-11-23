//! Built-in compositor screen lock verified via `crystal_sys::auth` (PAM on Linux).
//!
//! While locked, the compositor stops forwarding input to Wayland clients and
//! paints only the blurred wallpaper plus a centered glass unlock card. PAM
//! verification runs on a short-lived worker thread and wakes the main poll
//! loop through a [`Waker`] so the compositor never blocks or polls.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_PASSWORD_BYTES: usize = 128;

/// Snapshot of the lock screen passed to `DesktopState` for rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockView {
    pub username: String,
    pub time: String,
    pub dots: usize,
    pub checking: bool,
    pub error: Option<String>,
}

pub struct LockScreen {
    active: bool,
    username: String,
    password: Vec<u8>,
    shift_left: bool,
    shift_right: bool,
    ctrl_left: bool,
    ctrl_right: bool,
    caps_lock: bool,
    checking: bool,
    error: Option<String>,
    waker: Arc<Waker>,
    pending_result: Arc<Mutex<Option<Result<bool, String>>>>,
}

impl Drop for LockScreen {
    fn drop(&mut self) {
        zeroize(&mut self.password);
    }
}

impl LockScreen {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            active: false,
            username: String::new(),
            password: Vec::new(),
            shift_left: false,
            shift_right: false,
            ctrl_left: false,
            ctrl_right: false,
            caps_lock: false,
            checking: false,
            error: None,
            waker: Arc::new(Waker::new()?),
            pending_result: Arc::new(Mutex::new(None)),
        })
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn wakeup_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Activates the lock screen, clearing any prior input state.
    pub fn lock(&mut self) {
        self.clear_password();
        self.shift_left = false;
        self.shift_right = false;
        self.ctrl_left = false;
        self.ctrl_right = false;
        self.checking = false;
        self.error = None;
        self.username = crystal_sys::auth::current_username().unwrap_or_else(|_| "User".to_owned());
        self.active = true;
    }

    /// Processes a raw evdev key event while locked. Returns `true` if the
    /// visible lock-screen state changed.
    pub fn handle_key(&mut self, key: u32, pressed: bool) -> bool {
        if !self.active {
            return false;
        }
        match key {
            42 => {
                self.shift_left = pressed;
                return false;
            }
            54 => {
                self.shift_right = pressed;
                return false;
            }
            29 => {
                self.ctrl_left = pressed;
                return false;
            }
            97 => {
                self.ctrl_right = pressed;
                return false;
            }
            58 if pressed => {
                self.caps_lock = !self.caps_lock;
                return false;
            }
            _ => {}
        }
        if !pressed || self.checking {
            return false;
        }
        let ctrl = self.ctrl_left || self.ctrl_right;
        let shift = self.shift_left || self.shift_right;
        match key {
            // Enter / Keypad Enter
            28 | 96 => {
                if self.password.is_empty() {
                    return false;
                }
                self.start_verify();
                true
            }
            // BackSpace
            14 => {
                let changed = !self.password.is_empty() || self.error.is_some();
                if ctrl {
                    self.clear_password();
                } else if let Some(last) = self.password.last_mut() {
                    // SAFETY: `last` is a valid mutable byte in `self.password`.
                    unsafe { std::ptr::write_volatile(last, 0) };
                    self.password.pop();
                }
                self.error = None;
                changed
            }
            // Escape or Ctrl+U clears the entry.
            1 => {
                let changed = !self.password.is_empty() || self.error.is_some();
                self.clear_password();
                self.error = None;
                changed
            }
            22 if ctrl => {
                let changed = !self.password.is_empty() || self.error.is_some();
                self.clear_password();
                self.error = None;
                changed
            }
            _ if !ctrl => {
                if let Some(ch) = evdev_to_ascii(key, shift, self.caps_lock)
                    && self.password.len() < MAX_PASSWORD_BYTES
                {
                    self.password.push(ch);
                    self.error = None;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Consumes a completed background PAM check, if any. Returns `true` if
    /// the lock screen state changed (unlocked or error shown).
    pub fn poll_auth(&mut self) -> bool {
        let _ = self.waker.drain();
        let outcome = self.pending_result.lock().unwrap().take();
        let Some(outcome) = outcome else {
            return false;
        };
        self.checking = false;
        self.clear_password();
        match outcome {
            Ok(true) => {
                self.active = false;
                self.error = None;
            }
            Ok(false) => {
                self.error = Some("Incorrect password".to_owned());
            }
            Err(message) => {
                self.error = Some(message);
            }
        }
        true
    }

    /// Time until the lock screen clock's next minute boundary (zero extra wakeups).
    pub fn wake_timeout(&self) -> Option<Duration> {
        if !self.active {
            return None;
        }
        let secs_left = crystal_sys::time::local_time()
            .map(|t| 60u64.saturating_sub(u64::from(t.second)).max(1))
            .unwrap_or(60);
        Some(Duration::from_secs(secs_left))
    }

    /// Snapshot for `DesktopState`.
    pub fn view(&self) -> Option<LockView> {
        if !self.active {
            return None;
        }
        let time = crystal_sys::time::local_time()
            .map(|t| format!("{:02}:{:02}", t.hour, t.minute))
            .unwrap_or_else(|| "--:--".to_owned());
        Some(LockView {
            username: self.username.clone(),
            time,
            dots: self.password.len(),
            checking: self.checking,
            error: self.error.clone(),
        })
    }

    fn start_verify(&mut self) {
        let username = self.username.clone();
        let mut pw_bytes = std::mem::take(&mut self.password);
        self.checking = true;
        self.error = None;
        let result_slot = Arc::clone(&self.pending_result);
        let waker = Arc::clone(&self.waker);
        std::thread::spawn(move || {
            let outcome = match std::str::from_utf8(&pw_bytes) {
                Ok(pw) => crystal_sys::auth::verify_password(&username, pw)
                    .map_err(|error| format!("Authentication unavailable: {error}")),
                Err(_) => Ok(false),
            };
            zeroize(&mut pw_bytes);
            *result_slot.lock().unwrap() = Some(outcome);
            waker.wake();
        });
    }

    fn clear_password(&mut self) {
        zeroize(&mut self.password);
        self.password.clear();
    }
}

fn zeroize(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid mutable reference.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Translates a US-layout evdev keycode to printable ASCII for password entry.
fn evdev_to_ascii(key: u32, shift: bool, caps_lock: bool) -> Option<u8> {
    let letter = |lower: u8| -> u8 {
        if shift ^ caps_lock {
            lower.to_ascii_uppercase()
        } else {
            lower
        }
    };
    let pair = |normal: u8, shifted: u8| -> u8 { if shift { shifted } else { normal } };
    Some(match key {
        2 => pair(b'1', b'!'),
        3 => pair(b'2', b'@'),
        4 => pair(b'3', b'#'),
        5 => pair(b'4', b'$'),
        6 => pair(b'5', b'%'),
        7 => pair(b'6', b'^'),
        8 => pair(b'7', b'&'),
        9 => pair(b'8', b'*'),
        10 => pair(b'9', b'('),
        11 => pair(b'0', b')'),
        12 => pair(b'-', b'_'),
        13 => pair(b'=', b'+'),
        16 => letter(b'q'),
        17 => letter(b'w'),
        18 => letter(b'e'),
        19 => letter(b'r'),
        20 => letter(b't'),
        21 => letter(b'y'),
        22 => letter(b'u'),
        23 => letter(b'i'),
        24 => letter(b'o'),
        25 => letter(b'p'),
        26 => pair(b'[', b'{'),
        27 => pair(b']', b'}'),
        30 => letter(b'a'),
        31 => letter(b's'),
        32 => letter(b'd'),
        33 => letter(b'f'),
        34 => letter(b'g'),
        35 => letter(b'h'),
        36 => letter(b'j'),
        37 => letter(b'k'),
        38 => letter(b'l'),
        39 => pair(b';', b':'),
        40 => pair(b'\'', b'"'),
        41 => pair(b'`', b'~'),
        43 => pair(b'\\', b'|'),
        44 => letter(b'z'),
        45 => letter(b'x'),
        46 => letter(b'c'),
        47 => letter(b'v'),
        48 => letter(b'b'),
        49 => letter(b'n'),
        50 => letter(b'm'),
        51 => pair(b',', b'<'),
        52 => pair(b'.', b'>'),
        53 => pair(b'/', b'?'),
        55 => b'*',
        57 => b' ',
        71 => b'7',
        72 => b'8',
        73 => b'9',
        74 => b'-',
        75 => b'4',
        76 => b'5',
        77 => b'6',
        78 => b'+',
        79 => b'1',
        80 => b'2',
        81 => b'3',
        82 => b'0',
        83 => b'.',
        86 => pair(b'<', b'>'),
        98 => b'/',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_backspace_and_escape_update_dot_count() {
        let mut lock = LockScreen::new().expect("lock screen");
        assert!(!lock.is_active());
        lock.lock();
        assert!(lock.is_active());
        assert_eq!(lock.view().unwrap().dots, 0);

        assert!(lock.handle_key(30, true)); // 'a'
        assert!(!lock.handle_key(42, true)); // Shift_L
        assert!(lock.handle_key(48, true)); // 'B'
        assert!(!lock.handle_key(42, false));
        assert_eq!(lock.password, b"aB");
        assert_eq!(lock.view().unwrap().dots, 2);

        assert!(lock.handle_key(14, true)); // BackSpace
        assert_eq!(lock.password, b"a");
        assert_eq!(lock.view().unwrap().dots, 1);

        assert!(lock.handle_key(1, true)); // Escape
        assert!(lock.password.is_empty());
        assert_eq!(lock.view().unwrap().dots, 0);
    }

    #[test]
    fn evdev_to_ascii_handles_shift_and_caps_lock() {
        assert_eq!(evdev_to_ascii(30, false, false), Some(b'a'));
        assert_eq!(evdev_to_ascii(30, true, false), Some(b'A'));
        assert_eq!(evdev_to_ascii(30, false, true), Some(b'A'));
        assert_eq!(evdev_to_ascii(30, true, true), Some(b'a'));
        assert_eq!(evdev_to_ascii(2, false, true), Some(b'1'));
        assert_eq!(evdev_to_ascii(2, true, true), Some(b'!'));
    }
}
