//! Built-in compositor screen lock verified via `crystal_sys::auth` (PAM on Linux).
//!
//! While locked, the compositor stops forwarding input to Wayland clients and
//! paints only the blurred wallpaper plus a centered glass unlock card. PAM
//! verification runs on a short-lived worker thread and wakes the main poll
//! loop through a [`Waker`] so the compositor never blocks or polls.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use crystal_sys::xkb::{
    ComposeState as XkbComposeState, ComposeStatus, Keymap as XkbKeymap, RuleNames,
    State as XkbState,
};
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
    /// The configured keyboard layout (`us`, `gb`, `de`, ...), so the password
    /// reads the characters the keys are labelled with.
    layout: String,
    variant: String,
    options: String,
    model: String,
    xkb_state: Option<XkbState>,
    xkb_compose: Option<XkbComposeState>,
    username: String,
    password: Vec<u8>,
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
        let mut this = Self {
            active: false,
            layout: "us".to_owned(),
            variant: String::new(),
            options: String::new(),
            model: String::new(),
            xkb_state: None,
            xkb_compose: None,
            username: String::new(),
            password: Vec::new(),
            checking: false,
            error: None,
            waker: Arc::new(Waker::new()?),
            pending_result: Arc::new(Mutex::new(None)),
        };
        this.rebuild_xkb();
        Ok(this)
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Sets the keyboard layout password keys are read with.
    pub fn set_layout(&mut self, layout: &str) {
        self.set_xkb_config(layout, "", "", "");
    }

    /// Sets the full XKB layout, variant, options, and model for password entry.
    pub fn set_xkb_config(&mut self, layout: &str, variant: &str, options: &str, model: &str) {
        if self.layout == layout
            && self.variant == variant
            && self.options == options
            && self.model == model
        {
            return;
        }
        layout.clone_into(&mut self.layout);
        variant.clone_into(&mut self.variant);
        options.clone_into(&mut self.options);
        model.clone_into(&mut self.model);
        self.rebuild_xkb();
    }

    fn rebuild_xkb(&mut self) {
        let names = RuleNames {
            rules: None,
            model: (!self.model.is_empty()).then_some(self.model.as_str()),
            layout: (!self.layout.is_empty()).then_some(self.layout.as_str()),
            variant: (!self.variant.is_empty()).then_some(self.variant.as_str()),
            options: (!self.options.is_empty()).then_some(self.options.as_str()),
        };
        if let Ok(keymap) = XkbKeymap::from_names(&names) {
            self.xkb_state = keymap.new_state().ok();
            let locale = std::env::var("LC_ALL")
                .ok()
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var("LC_CTYPE").ok().filter(|v| !v.is_empty()))
                .or_else(|| std::env::var("LANG").ok().filter(|v| !v.is_empty()))
                .unwrap_or_else(|| "C.UTF-8".to_owned());
            self.xkb_compose = keymap
                .new_compose(&locale)
                .or_else(|_| keymap.new_compose("en_US.UTF-8"))
                .or_else(|_| keymap.new_compose("C.UTF-8"))
                .ok();
        } else {
            self.xkb_state = None;
            self.xkb_compose = None;
        }
    }

    pub fn wakeup_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Activates the lock screen, clearing any prior input state.
    pub fn lock(&mut self) {
        self.clear_password();
        self.checking = false;
        self.error = None;
        if let Some(state) = &mut self.xkb_state {
            let locked = state.modifiers().locked;
            let group = state.modifiers().group;
            state.update_mask(0, 0, locked, 0, 0, group);
        }
        if let Some(compose) = &mut self.xkb_compose {
            compose.reset();
        }
        self.username = crystal_sys::auth::current_username().unwrap_or_else(|_| "User".to_owned());
        self.active = true;
    }

    /// Processes a raw evdev key event while locked. Returns `true` if the
    /// visible lock-screen state changed.
    pub fn handle_key(&mut self, key: u32, pressed: bool) -> bool {
        if !self.active {
            return false;
        }
        if let Some(state) = &mut self.xkb_state {
            state.update_key(key, pressed);
        }
        if !pressed || self.checking {
            return false;
        }
        let ctrl = self
            .xkb_state
            .as_ref()
            .is_some_and(|state| state.mod_active("Control"));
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
                if let Some(compose) = &mut self.xkb_compose {
                    compose.reset();
                }
                let changed = !self.password.is_empty() || self.error.is_some();
                if ctrl {
                    self.clear_password();
                } else {
                    // One whole character (`£` is two bytes), each byte
                    // zeroed in place before it leaves the buffer.
                    while let Some(&last) = self.password.last() {
                        let end = self.password.len();
                        crystal_sys::secret::zeroize(&mut self.password[end - 1..]);
                        self.password.pop();
                        if last & 0xc0 != 0x80 {
                            break;
                        }
                    }
                }
                self.error = None;
                changed
            }
            // Escape or Ctrl+U clears the entry.
            1 => {
                if let Some(compose) = &mut self.xkb_compose {
                    compose.reset();
                }
                let changed = !self.password.is_empty() || self.error.is_some();
                self.clear_password();
                self.error = None;
                changed
            }
            22 if ctrl => {
                if let Some(compose) = &mut self.xkb_compose {
                    compose.reset();
                }
                let changed = !self.password.is_empty() || self.error.is_some();
                self.clear_password();
                self.error = None;
                changed
            }
            _ if !ctrl => {
                let text = self.translate_password_text(key);
                if let Some(text) = text {
                    let appended = !text.is_empty()
                        && !text.chars().any(char::is_control)
                        && self.password.len() + text.len() <= MAX_PASSWORD_BYTES;
                    if appended {
                        self.password.extend_from_slice(text.as_bytes());
                        self.error = None;
                    }
                    let mut bytes = text.into_bytes();
                    crystal_sys::secret::zeroize(&mut bytes);
                    return appended;
                }
                false
            }
            _ => false,
        }
    }

    fn translate_password_text(&mut self, key: u32) -> Option<String> {
        let state = self.xkb_state.as_ref()?;
        let sym = state.key_sym(key);
        if let Some(compose) = &mut self.xkb_compose {
            match compose.feed(sym) {
                ComposeStatus::Composing | ComposeStatus::Cancelled => return None,
                ComposeStatus::Composed(text) => return Some(text),
                ComposeStatus::Nothing => {}
            }
        }
        state.key_utf8(key)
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
            // One dot per character, not per UTF-8 byte.
            dots: self
                .password
                .iter()
                .filter(|&&byte| byte & 0xc0 != 0x80)
                .count(),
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
    crystal_sys::secret::zeroize(bytes);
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
    fn uk_layout_reads_the_characters_on_the_keys() {
        let mut lock = LockScreen::new().expect("lock screen");
        lock.set_layout("gb");
        lock.lock();
        // Shift+' is @ and Shift+2 is " on a UK keyboard; Shift+3 is £.
        for (key, shift) in [(40, true), (3, true), (4, true), (43, false), (86, true)] {
            if shift {
                lock.handle_key(42, true);
            }
            assert!(lock.handle_key(key, true));
            lock.handle_key(42, false);
        }
        assert_eq!(lock.password, "@\"£#|".as_bytes());
        assert_eq!(lock.view().unwrap().dots, 5);
        // Backspace removes the whole `|`, then the whole two-byte `£`.
        assert!(lock.handle_key(14, true));
        assert!(lock.handle_key(14, true));
        assert!(lock.handle_key(14, true));
        assert_eq!(lock.password, "@\"".as_bytes());
        assert_eq!(lock.view().unwrap().dots, 2);

        let mut us = LockScreen::new().expect("lock screen");
        us.lock();
        us.handle_key(42, true);
        us.handle_key(40, true);
        us.handle_key(3, true);
        assert_eq!(us.password, b"\"@");
    }

    #[test]
    fn dead_keys_work_on_lock_screen() {
        let mut lock = LockScreen::new().expect("lock screen");
        lock.set_xkb_config("us", "intl", "", "");
        lock.lock();
        // Dead acute (evdev 40) + e (evdev 18) -> "é".
        assert!(!lock.handle_key(40, true));
        assert!(lock.handle_key(18, true));
        assert_eq!(lock.password, "é".as_bytes());
        assert_eq!(lock.view().unwrap().dots, 1);
    }
}
