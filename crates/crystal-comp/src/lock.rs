//! Built-in compositor screen lock verified through PAM.
//!
//! While locked, the compositor stops forwarding input to Wayland clients and
//! paints only the blurred wallpaper plus a centered glass unlock card. PAM
//! runs on short-lived worker threads that wake the main poll loop through a
//! [`Waker`], so the compositor never blocks or polls.
//!
//! The typed password goes to the `crystal-lock` service (falling back to
//! `system-auth` or `login`), whose stack may ask a security key or smart
//! card first (`pam_u2f`, `pam_pkcs11`). Beside it, the `crystal-fingerprint`
//! service waits on the reader (`pam_fprintd`) from the moment the screen
//! locks. Either unlocks. PAM's messages ("Touch your security key") show
//! under the password field.

use crate::sync::Locked;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use crystal_sys::session::{Message, Pam};
use crystal_sys::xkb::{
    ComposeState as XkbComposeState, ComposeStatus, Keymap as XkbKeymap, RuleNames,
    State as XkbState,
};
use crystal_wayland::a11y::{
    A11yNode, A11ySnapshot, ActionFlags, Rect, Role, SanitizePolicy, StateFlags,
};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_PASSWORD_BYTES: usize = 128;
const FINGERPRINT_SERVICE: &str = "crystal-fingerprint";
/// A fingerprint run that fails sooner than this found no reader or no
/// enrolled finger, so a key press does not start another.
const FINGERPRINT_UNAVAILABLE: Duration = Duration::from_secs(2);

/// Decoded square profile picture for the lock screen, dropped on unlock.
#[derive(Clone, Debug)]
pub struct LockAvatar {
    pub size: u32,
    pub pixels: Arc<[u32]>,
}

impl PartialEq for LockAvatar {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size && Arc::ptr_eq(&self.pixels, &other.pixels)
    }
}

impl Eq for LockAvatar {}

const LOCK_AVATAR_PIXELS: u32 = 112;

fn load_lock_avatar() -> Option<LockAvatar> {
    let path = crystal_config::current_user_avatar_path()?;
    let image = crystal_renderer::open_png(&path).ok()?;
    let pixels = crystal_renderer::scale_argb_cover(&image, LOCK_AVATAR_PIXELS, LOCK_AVATAR_PIXELS);
    Some(LockAvatar {
        size: LOCK_AVATAR_PIXELS,
        pixels: Arc::from(pixels),
    })
}

/// Snapshot of the lock screen passed to `DesktopState` for rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockView {
    pub username: String,
    pub avatar: Option<LockAvatar>,
    pub time: String,
    pub dots: usize,
    pub checking: bool,
    pub error: Option<String>,
    /// What PAM last said ("Place your finger on the reader").
    pub hint: Option<String>,
    /// Notification lines the shell allows here (a count or previews).
    pub info: Vec<String>,
    /// The track playing and whether it plays (MPRIS, from the shell).
    pub media: Option<(String, bool)>,
}

/// Most notification lines the lock screen shows.
pub const MAX_INFO_LINES: usize = 4;
const MAX_INFO_CHARS: usize = 90;

/// What the auth workers report back to the compositor thread. Each result
/// carries the lock generation it belongs to; stale ones are dropped.
#[derive(Default)]
struct Shared {
    password: Option<(u64, Result<bool, String>)>,
    fingerprint: Option<(u64, (bool, Duration))>,
    hint: Option<(u64, String)>,
    /// The lock generation of the fingerprint worker holding the reader,
    /// if one runs. It may outlive its lock (the password unlocked first);
    /// a second worker would only find the reader taken.
    fingerprint_busy: Option<u64>,
}

/// Stores a worker's result unless the slot already holds one from a newer
/// lock generation: a worker outliving its lock must not replace the
/// current attempt's answer, or that attempt would wait forever.
fn publish<T>(slot: &mut Option<(u64, T)>, generation: u64, value: T) {
    if slot.as_ref().is_none_or(|(held, _)| *held <= generation) {
        *slot = Some((generation, value));
    }
}

/// When to answer a `lock` request with `lock_shown`: the shell holds a
/// logind sleep delay until then, so the machine never suspends showing
/// the desktop. The answer waits for a lock frame that finished flipping,
/// or comes at once when the display is off (it was concealed and shows
/// nothing until the lock screen is drawn). Waiting costs no timer: the
/// flip's completion wakes the loop.
#[derive(Clone, Copy, Debug, Default)]
pub struct LockShown {
    waiting: bool,
    /// A frame with the lock screen was presented since it locked.
    drawn: bool,
}

impl LockShown {
    /// The shell asked for a lock.
    pub fn requested(&mut self) {
        self.waiting = true;
    }

    /// The lock screen just appeared (any cause): nothing of it is drawn.
    pub fn locked(&mut self) {
        self.drawn = false;
    }

    /// A frame was presented; `locked` is whether the lock screen was up.
    pub fn presented(&mut self, locked: bool) {
        self.drawn = locked;
    }

    /// The answer due now, if any: `true` once the lock is on screen (or
    /// the display is off), `false` when the session is not locked.
    pub fn take(&mut self, locked: bool, output_active: bool, frame_pending: bool) -> Option<bool> {
        if !self.waiting {
            return None;
        }
        let answer = if !locked {
            Some(false)
        } else if !output_active || (self.drawn && !frame_pending) {
            Some(true)
        } else {
            None
        };
        self.waiting &= answer.is_none();
        answer
    }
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
    avatar: Option<LockAvatar>,
    password: Vec<u8>,
    checking: bool,
    error: Option<String>,
    hint: Option<String>,
    info: Vec<String>,
    media: Option<(String, bool)>,
    waker: Arc<Waker>,
    shared: Arc<Mutex<Shared>>,
    /// Bumped on every lock and unlock.
    generation: u64,
    /// A fingerprint run waits for an earlier lock's worker to free the
    /// reader.
    fingerprint_wanted: bool,
    /// The reader and an enrolled finger exist (a run lasted long enough).
    fingerprint_usable: bool,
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
            avatar: None,
            // Allocated once: growing it would leave copies of the prefix in
            // freed memory.
            password: Vec::with_capacity(MAX_PASSWORD_BYTES),
            checking: false,
            error: None,
            hint: None,
            info: Vec::new(),
            media: None,
            waker: Arc::new(Waker::new()?),
            shared: Arc::new(Mutex::new(Shared::default())),
            generation: 0,
            fingerprint_wanted: false,
            fingerprint_usable: false,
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
        self.username = crystal_sys::users::current_name().unwrap_or_else(|_| "User".to_owned());
        self.avatar = load_lock_avatar();
        self.hint = None;
        self.generation += 1;
        self.active = true;
        self.start_fingerprint();
    }

    /// Waits on the fingerprint reader through `pam_fprintd`, when the
    /// `crystal-fingerprint` PAM service is installed.
    fn start_fingerprint(&mut self) {
        if !Path::new("/etc/pam.d").join(FINGERPRINT_SERVICE).exists() {
            return;
        }
        {
            let mut shared = self.shared.locked();
            match shared.fingerprint_busy {
                Some(generation) if generation == self.generation => return,
                // An earlier lock's worker still holds the reader: this
                // lock's starts when it is done (`poll_auth`).
                Some(_) => {
                    self.fingerprint_wanted = true;
                    return;
                }
                None => shared.fingerprint_busy = Some(self.generation),
            }
        }
        let (username, generation) = (self.username.clone(), self.generation);
        let (shared, waker) = (Arc::clone(&self.shared), Arc::clone(&self.waker));
        let started = std::thread::Builder::new()
            .name("crystal-lock-fprint".into())
            .spawn(move || {
                let start = Instant::now();
                // A panic reports a failed scan, so the lock screen never
                // waits on a reader that is gone.
                let ok = catch_unwind(AssertUnwindSafe(|| {
                    Pam::start(FINGERPRINT_SERVICE, &username).is_ok_and(|mut pam| {
                        let mut converse = |message: Message<'_>| {
                            if let Message::Info(text) | Message::Error(text) = message {
                                report_hint(&shared, &waker, generation, text);
                            }
                            None
                        };
                        pam.authenticate(&mut converse).is_ok()
                            && pam.account(&mut converse).is_ok_and(|expired| !expired)
                    })
                }))
                .unwrap_or(false);
                {
                    let mut shared = shared.locked();
                    publish(&mut shared.fingerprint, generation, (ok, start.elapsed()));
                    shared.fingerprint_busy = None;
                }
                waker.wake();
            });
        if started.is_err() {
            self.shared.locked().fingerprint_busy = None;
        }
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
        // A key press after a fingerprint timeout offers the reader again.
        if self.fingerprint_usable {
            self.start_fingerprint();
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

    /// Consumes finished background PAM checks and messages. Returns `true`
    /// if the lock screen state changed (unlocked, error, or hint shown).
    pub fn poll_auth(&mut self) -> bool {
        let _ = self.waker.drain();
        let (password, fingerprint, hint, reader_busy) = {
            let mut shared = self.shared.locked();
            (
                shared.password.take(),
                shared.fingerprint.take(),
                shared.hint.take(),
                shared.fingerprint_busy.is_some(),
            )
        };
        // The earlier lock's worker let go of the reader: this lock's turn.
        if self.active && self.fingerprint_wanted && !reader_busy {
            self.fingerprint_wanted = false;
            self.start_fingerprint();
        }
        let current = |generation: &u64| *generation == self.generation;
        let mut changed = false;
        if let Some((_, text)) = hint.filter(|(g, _)| current(g)) {
            changed |= self.hint.as_deref() != Some(text.as_str());
            self.hint = Some(text);
        }
        if let Some((_, (ok, took))) = fingerprint.filter(|(g, _)| current(g)) {
            self.fingerprint_usable |= took >= FINGERPRINT_UNAVAILABLE;
            if ok && self.active {
                self.unlock();
                return true;
            }
            // The reader gave up: drop its hint until a key wakes it.
            if self.hint.take().is_some() {
                changed = true;
            }
        }
        if let Some((_, outcome)) = password.filter(|(g, _)| current(g)) {
            self.checking = false;
            self.clear_password();
            match outcome {
                Ok(true) => self.unlock(),
                Ok(false) => self.error = Some("Incorrect password".to_owned()),
                Err(message) => self.error = Some(message),
            }
            changed = true;
        }
        changed
    }

    fn unlock(&mut self) {
        self.active = false;
        self.fingerprint_wanted = false;
        self.avatar = None;
        self.error = None;
        self.hint = None;
        self.checking = false;
        self.clear_password();
        // Late results from this lock are ignored.
        self.generation += 1;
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
    /// What [`Self::view`] shows, hashed without building it: the loop
    /// rebuilds the view (and its strings) only when this changes.
    pub fn view_key(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        if !self.active {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        crystal_sys::time::local_time()
            .map(|t| (t.hour, t.minute))
            .hash(&mut hasher);
        self.username.hash(&mut hasher);
        self.avatar
            .as_ref()
            .map(|avatar| {
                (
                    avatar.size,
                    Arc::as_ptr(&avatar.pixels).cast::<u32>() as usize,
                )
            })
            .hash(&mut hasher);
        self.password
            .iter()
            .filter(|&&byte| byte & 0xc0 != 0x80)
            .count()
            .hash(&mut hasher);
        (
            self.checking,
            &self.error,
            &self.hint,
            &self.info,
            &self.media,
        )
            .hash(&mut hasher);
        Some(hasher.finish())
    }

    pub fn view(&self) -> Option<LockView> {
        if !self.active {
            return None;
        }
        let time = crystal_sys::time::local_time()
            .map(|t| format!("{:02}:{:02}", t.hour, t.minute))
            .unwrap_or_else(|| "--:--".to_owned());
        Some(LockView {
            username: self.username.clone(),
            avatar: self.avatar.clone(),
            time,
            // One dot per character, not per UTF-8 byte.
            dots: self
                .password
                .iter()
                .filter(|&&byte| byte & 0xc0 != 0x80)
                .count(),
            checking: self.checking,
            error: self.error.clone(),
            hint: self.hint.clone(),
            info: self.info.clone(),
            media: self.media.clone(),
        })
    }

    /// The lock screen's public controls for the screen reader
    /// (`plan/accessibility_agent_spec.md`, "Lock screen"): who is locked,
    /// the time, the password field (secret: no text, length, or caret),
    /// a live status line (checking, errors, and PAM hints), the
    /// notification lines, and the track playing. `None` while unlocked.
    /// Nothing in it changes while a password is typed.
    pub fn a11y_tree(&self) -> Option<A11ySnapshot> {
        self.view().map(|view| lock_tree(&view))
    }

    /// What the shell lets the lock screen show: `media` is "\u{1}" (playing)
    /// or "\u{2}" (paused) then the track line, or empty; `lines` holds
    /// notification lines separated by newlines.
    pub fn set_info(&mut self, media: &str, lines: &str) {
        let clip = |text: &str| text.chars().take(MAX_INFO_CHARS).collect::<String>();
        self.info = lines
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(MAX_INFO_LINES)
            .map(clip)
            .collect();
        self.media = match media.chars().next() {
            Some('\u{1}') => Some((clip(&media[1..]), true)),
            Some('\u{2}') => Some((clip(&media[1..]), false)),
            _ => None,
        };
    }

    fn start_verify(&mut self) {
        let username = self.username.clone();
        // The next attempt types into a buffer of its own, also allocated
        // once.
        let mut pw_bytes =
            std::mem::replace(&mut self.password, Vec::with_capacity(MAX_PASSWORD_BYTES));
        self.checking = true;
        self.error = None;
        let generation = self.generation;
        let (shared, waker) = (Arc::clone(&self.shared), Arc::clone(&self.waker));
        std::thread::spawn(move || {
            // A panic still answers, so the field never stays "checking".
            let outcome = catch_unwind(AssertUnwindSafe(|| match std::str::from_utf8(&pw_bytes) {
                Ok(password) => verify(&username, password, &shared, &waker, generation),
                Err(_) => Ok(false),
            }))
            .unwrap_or_else(|_| Err("Authentication failed unexpectedly".into()));
            zeroize(&mut pw_bytes);
            publish(&mut shared.locked().password, generation, outcome);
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

fn report_hint(shared: &Mutex<Shared>, waker: &Waker, generation: u64, text: &str) {
    let text: String = text.trim().chars().take(120).collect();
    if text.is_empty() {
        return;
    }
    publish(&mut shared.locked().hint, generation, text);
    waker.wake();
}

/// The PAM service for the password: Crystal's own when installed.
fn password_service() -> &'static str {
    ["crystal-lock", "system-auth"]
        .into_iter()
        .find(|service| Path::new("/etc/pam.d").join(service).exists())
        .unwrap_or("login")
}

/// Runs the password service. The first hidden prompt gets the typed
/// password (or a security key's PIN, if that is what the stack asks for);
/// a second one has no answer and fails the check.
///
/// `Ok(false)` only for a wrong password. A locked account (`pam_faillock`
/// says so and fails like a wrong password), an expired or refused
/// account, and an unavailable service are `Err` with what PAM said, so
/// nobody keeps typing the right password into a locked account.
fn verify(
    username: &str,
    password: &str,
    shared: &Mutex<Shared>,
    waker: &Waker,
    generation: u64,
) -> Result<bool, String> {
    let mut pam = Pam::start(password_service(), username)
        .map_err(|error| format!("Authentication unavailable: {error}"))?;
    let mut answered = false;
    let mut said: Option<String> = None;
    let mut converse = |message: Message<'_>| match message {
        Message::Secret(_) | Message::Visible(_) if !answered => {
            answered = true;
            Some(password.to_owned())
        }
        Message::Info(text) => {
            report_hint(shared, waker, generation, text);
            None
        }
        Message::Error(text) => {
            report_hint(shared, waker, generation, text);
            said = Some(text.trim().chars().take(120).collect());
            None
        }
        _ => None,
    };
    if let Err(reason) = pam.authenticate(&mut converse) {
        return failure(pam.wrong_credentials(), said, reason);
    }
    // An expired password still unlocks; it is changed at the next login.
    match pam.account(&mut converse) {
        Ok(_) => Ok(true),
        Err(reason) => failure(false, said, reason),
    }
}

/// How a failed check reads: a wrong password, unless PAM said something
/// else (the account is locked) or failed for another reason.
fn failure(wrong: bool, said: Option<String>, reason: String) -> Result<bool, String> {
    match said.filter(|text| !text.is_empty()) {
        Some(text) => Err(text),
        None if wrong => Ok(false),
        None => Err(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_shown_waits_for_a_finished_lock_frame() {
        let mut shown = LockShown::default();
        assert_eq!(shown.take(true, true, false), None, "nothing asked");
        // Asked while unlocked frames are on screen.
        shown.presented(false);
        shown.requested();
        shown.locked();
        assert_eq!(shown.take(true, true, false), None, "not drawn yet");
        shown.presented(true);
        assert_eq!(shown.take(true, true, true), None, "flip in flight");
        assert_eq!(shown.take(true, true, false), Some(true));
        assert_eq!(shown.take(true, true, false), None, "answered once");
        // Already locked and drawn: answered at once.
        shown.requested();
        assert_eq!(shown.take(true, true, false), Some(true));
        // A display that is off has nothing to draw first.
        shown.locked();
        shown.requested();
        assert_eq!(shown.take(true, false, false), Some(true));
        // Locking refused (deterministic): told so, not left waiting.
        shown.requested();
        assert_eq!(shown.take(false, true, false), Some(false));
    }

    /// A worker from an earlier lock (still in PAM when fingerprint
    /// unlocked) must not replace the current attempt's result.
    #[test]
    fn a_stale_worker_never_replaces_a_newer_result() {
        let mut slot: Option<(u64, Result<bool, String>)> = None;
        publish(&mut slot, 2, Ok(false));
        publish(
            &mut slot,
            1,
            Err("late failure from the previous lock".into()),
        );
        assert_eq!(slot, Some((2, Ok(false))));
        publish(&mut slot, 3, Ok(true));
        assert_eq!(slot, Some((3, Ok(true))));
    }

    #[test]
    fn only_wrong_passwords_read_as_incorrect() {
        assert_eq!(
            failure(true, None, "Authentication failure".into()),
            Ok(false)
        );
        let locked = "The account is locked due to 3 failed logins.";
        assert_eq!(
            failure(true, Some(locked.into()), "Authentication failure".into()),
            Err(locked.into())
        );
        let unavailable = "Authentication service cannot retrieve authentication info";
        assert_eq!(
            failure(false, None, unavailable.into()),
            Err(unavailable.into())
        );
    }

    #[test]
    fn the_password_buffer_never_moves() {
        let mut lock = LockScreen::new().expect("lock screen");
        lock.lock();
        let buffer = lock.password.as_ptr();
        for _ in 0..MAX_PASSWORD_BYTES + 4 {
            lock.handle_key(30, true); // 'a'
        }
        assert_eq!(lock.password.len(), MAX_PASSWORD_BYTES);
        assert_eq!(lock.password.as_ptr(), buffer);
    }

    #[test]
    fn a_fingerprint_worker_from_an_earlier_lock_is_waited_for() {
        let mut lock = LockScreen::new().expect("lock screen");
        // As if the previous lock's worker still holds the reader.
        lock.shared.locked().fingerprint_busy = Some(lock.generation);
        lock.generation += 1;
        lock.active = true;
        let installed = Path::new("/etc/pam.d").join(FINGERPRINT_SERVICE).exists();
        lock.start_fingerprint();
        assert_eq!(lock.fingerprint_wanted, installed);
        assert_eq!(
            lock.shared.locked().fingerprint_busy,
            Some(lock.generation - 1)
        );
    }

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

/// Node ids of the lock screen's tree: fixed, so the reader's cursor and
/// focus survive updates.
const LOCK_NODE_USER: u64 = 1;
const LOCK_NODE_TIME: u64 = 2;
const LOCK_NODE_PASSWORD: u64 = 3;
const LOCK_NODE_STATUS: u64 = 4;
const LOCK_NODE_MEDIA: u64 = 5;
const LOCK_NODE_INFO: u64 = 16;

fn lock_tree(view: &LockView) -> A11ySnapshot {
    let node = |id, role, label: &str, value: Option<String>, states| A11yNode {
        id,
        role,
        label: label.to_owned(),
        value,
        selection: None,
        rect: Rect::default(),
        states,
        actions: ActionFlags::NONE,
        children: Vec::new(),
    };
    let status = if view.checking {
        "Checking password".to_owned()
    } else {
        view.error
            .clone()
            .or_else(|| view.hint.clone())
            .unwrap_or_default()
    };
    let mut nodes = vec![
        node(0, Role::Window, "", None, StateFlags::NONE),
        node(
            LOCK_NODE_USER,
            Role::Heading,
            &format!("Locked: {}", view.username),
            None,
            StateFlags::NONE,
        ),
        node(
            LOCK_NODE_TIME,
            Role::Label,
            "Time",
            Some(view.time.clone()),
            StateFlags::NONE,
        ),
        node(
            LOCK_NODE_PASSWORD,
            Role::TextField,
            "Password",
            None,
            StateFlags::SECRET.union(StateFlags::FOCUSED),
        ),
        node(
            LOCK_NODE_STATUS,
            Role::Label,
            "",
            Some(status),
            StateFlags::LIVE,
        ),
    ];
    if let Some((track, playing)) = &view.media {
        nodes.push(node(
            LOCK_NODE_MEDIA,
            Role::Label,
            if *playing { "Playing" } else { "Paused" },
            Some(track.clone()),
            StateFlags::NONE,
        ));
    }
    for (index, line) in view.info.iter().enumerate() {
        nodes.push(node(
            LOCK_NODE_INFO + index as u64,
            Role::Label,
            line,
            None,
            StateFlags::NONE,
        ));
    }
    nodes[0].children = (1..nodes.len() as u32).collect();
    let mut tree = A11ySnapshot {
        generation: 0,
        truncated: false,
        nodes,
    };
    // The same cleaning as any app's tree: notification lines and track
    // names come from other apps.
    crystal_wayland::a11y::sanitize(&mut tree, SanitizePolicy::default());
    tree
}

#[cfg(test)]
mod a11y_tests {
    use super::*;

    fn view(dots: usize) -> LockView {
        LockView {
            username: "ada".into(),
            avatar: None,
            time: "09:41".into(),
            dots,
            checking: false,
            error: None,
            hint: None,
            info: vec!["2 new messages".into()],
            media: Some(("Song \u{202e}tag".into(), true)),
        }
    }

    #[test]
    fn the_lock_tree_hides_the_password_and_ignores_typing() {
        let empty = lock_tree(&view(0));
        assert_eq!(lock_tree(&view(7)), empty, "typing changes nothing");
        assert!(crystal_wayland::a11y::validate(&empty).is_ok());
        let password = empty
            .nodes
            .iter()
            .find(|n| n.role == Role::TextField)
            .unwrap();
        assert!(password.states.contains(StateFlags::SECRET));
        assert!(password.states.contains(StateFlags::FOCUSED));
        assert_eq!((password.value.as_ref(), password.selection), (None, None));
        let media = empty.nodes.iter().find(|n| n.label == "Playing").unwrap();
        assert_eq!(
            media.value.as_deref(),
            Some("Song tag"),
            "spoofing stripped"
        );
        let mut failed = view(3);
        failed.error = Some("Wrong password".into());
        let status = lock_tree(&failed)
            .nodes
            .into_iter()
            .find(|n| n.id == LOCK_NODE_STATUS)
            .unwrap();
        assert!(status.states.contains(StateFlags::LIVE));
        assert_eq!(status.value.as_deref(), Some("Wrong password"));
    }
}
