//! Runtime-loaded XKB keymap, state, and Compose support (`libxkbcommon.so.0`).
//!
//! `libxkbcommon.so.0` is loaded on first use through `dlopen` so Crystal has
//! no link-time dependency on it and stays strictly behind `crystal-sys`.

use super::ffi;
use crate::input::KeyboardLeds;
use crate::xkb::{ComposeStatus, ModifiersState, RuleNames};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::ptr;
use std::sync::OnceLock;

const XKB_CONTEXT_NO_FLAGS: u32 = 0;
const XKB_KEYMAP_COMPILE_NO_FLAGS: u32 = 0;
const XKB_KEYMAP_FORMAT_TEXT_V1: u32 = 1;
const XKB_KEY_UP: u32 = 0;
const XKB_KEY_DOWN: u32 = 1;

const XKB_STATE_MODS_DEPRESSED: u32 = 1 << 0;
const XKB_STATE_MODS_LATCHED: u32 = 1 << 1;
const XKB_STATE_MODS_LOCKED: u32 = 1 << 2;
const XKB_STATE_MODS_EFFECTIVE: u32 = 1 << 3;
const XKB_STATE_LAYOUT_DEPRESSED: u32 = 1 << 4;
const XKB_STATE_LAYOUT_LATCHED: u32 = 1 << 5;
const XKB_STATE_LAYOUT_LOCKED: u32 = 1 << 6;
const XKB_STATE_LAYOUT_EFFECTIVE: u32 = 1 << 7;
const XKB_STATE_LEDS: u32 = 1 << 8;

const XKB_COMPOSE_COMPILE_NO_FLAGS: u32 = 0;
const XKB_COMPOSE_STATE_NO_FLAGS: u32 = 0;
const XKB_COMPOSE_NOTHING: u32 = 0;
const XKB_COMPOSE_COMPOSING: u32 = 1;
const XKB_COMPOSE_COMPOSED: u32 = 2;
const XKB_COMPOSE_CANCELLED: u32 = 3;

const XKB_LOG_LEVEL_CRITICAL: u32 = 10;

/// Evdev keycodes are offset by 8 in XKB.
const EVDEV_OFFSET: u32 = 8;

#[repr(C)]
struct XkbRuleNamesC {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

struct XkbApi {
    _lib: *mut c_void,
    context_new: unsafe extern "C" fn(flags: u32) -> *mut c_void,
    context_unref: unsafe extern "C" fn(ctx: *mut c_void),
    context_set_log_level: unsafe extern "C" fn(ctx: *mut c_void, level: u32),
    keymap_new_from_names: unsafe extern "C" fn(
        ctx: *mut c_void,
        names: *const XkbRuleNamesC,
        flags: u32,
    ) -> *mut c_void,
    keymap_new_from_string: unsafe extern "C" fn(
        ctx: *mut c_void,
        string: *const c_char,
        format: u32,
        flags: u32,
    ) -> *mut c_void,
    keymap_get_as_string: unsafe extern "C" fn(keymap: *mut c_void, format: u32) -> *mut c_char,
    keymap_unref: unsafe extern "C" fn(keymap: *mut c_void),
    keymap_num_layouts: unsafe extern "C" fn(keymap: *mut c_void) -> u32,
    keymap_layout_get_name: unsafe extern "C" fn(keymap: *mut c_void, idx: u32) -> *const c_char,
    state_new: unsafe extern "C" fn(keymap: *mut c_void) -> *mut c_void,
    state_unref: unsafe extern "C" fn(state: *mut c_void),
    state_update_key: unsafe extern "C" fn(state: *mut c_void, key: u32, direction: u32) -> u32,
    state_update_mask: unsafe extern "C" fn(
        state: *mut c_void,
        depressed_mods: u32,
        latched_mods: u32,
        locked_mods: u32,
        depressed_layout: u32,
        latched_layout: u32,
        locked_layout: u32,
    ) -> u32,
    state_serialize_mods: unsafe extern "C" fn(state: *mut c_void, components: u32) -> u32,
    state_serialize_layout: unsafe extern "C" fn(state: *mut c_void, components: u32) -> u32,
    state_led_name_is_active:
        unsafe extern "C" fn(state: *mut c_void, name: *const c_char) -> c_int,
    state_mod_name_is_active:
        unsafe extern "C" fn(state: *mut c_void, name: *const c_char, kind: u32) -> c_int,
    state_key_get_one_sym: unsafe extern "C" fn(state: *mut c_void, key: u32) -> u32,
    state_key_get_utf8:
        unsafe extern "C" fn(state: *mut c_void, key: u32, buf: *mut c_char, size: usize) -> c_int,
    state_get_keymap: unsafe extern "C" fn(state: *mut c_void) -> *mut c_void,
    keymap_num_layouts_for_key: unsafe extern "C" fn(keymap: *mut c_void, key: u32) -> u32,
    keymap_key_get_syms_by_level: unsafe extern "C" fn(
        keymap: *mut c_void,
        key: u32,
        layout: u32,
        level: u32,
        syms: *mut *const u32,
    ) -> c_int,
    keysym_to_utf32: unsafe extern "C" fn(keysym: u32) -> u32,
    compose_table_new_from_locale:
        unsafe extern "C" fn(ctx: *mut c_void, locale: *const c_char, flags: u32) -> *mut c_void,
    compose_table_unref: unsafe extern "C" fn(table: *mut c_void),
    compose_state_new: unsafe extern "C" fn(table: *mut c_void, flags: u32) -> *mut c_void,
    compose_state_unref: unsafe extern "C" fn(state: *mut c_void),
    compose_state_feed: unsafe extern "C" fn(state: *mut c_void, keysym: u32) -> u32,
    compose_state_get_status: unsafe extern "C" fn(state: *mut c_void) -> u32,
    compose_state_get_utf8:
        unsafe extern "C" fn(state: *mut c_void, buf: *mut c_char, size: usize) -> c_int,
    compose_state_reset: unsafe extern "C" fn(state: *mut c_void),
}

// SAFETY: `XkbApi` stores only immutable function pointers and a process-wide
// `dlopen` handle that is never closed.
unsafe impl Send for XkbApi {}
// SAFETY: all fields are immutable after initialization.
unsafe impl Sync for XkbApi {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    // SAFETY: `handle` came from `dlopen` and `name` is NUL-terminated.
    let sym = unsafe { ffi::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return Err(format!(
            "missing libxkbcommon symbol {}",
            name.to_string_lossy()
        ));
    }
    // SAFETY: `T` is a C function pointer matching `<xkbcommon/xkbcommon.h>`.
    Ok(unsafe { std::mem::transmute_copy(&sym) })
}

fn api() -> io::Result<&'static XkbApi> {
    static API: OnceLock<Result<XkbApi, String>> = OnceLock::new();
    let res = API.get_or_init(|| {
        // SAFETY: NUL-terminated soname.
        let handle = unsafe { ffi::dlopen(c"libxkbcommon.so.0".as_ptr(), ffi::RTLD_NOW) };
        if handle.is_null() {
            return Err("cannot load libxkbcommon.so.0".to_owned());
        }
        // SAFETY: symbol signatures match `<xkbcommon/xkbcommon.h>` and
        // `<xkbcommon/xkbcommon-compose.h>`.
        unsafe {
            Ok(XkbApi {
                _lib: handle,
                context_new: load_sym(handle, c"xkb_context_new")?,
                context_unref: load_sym(handle, c"xkb_context_unref")?,
                context_set_log_level: load_sym(handle, c"xkb_context_set_log_level")?,
                keymap_new_from_names: load_sym(handle, c"xkb_keymap_new_from_names")?,
                keymap_new_from_string: load_sym(handle, c"xkb_keymap_new_from_string")?,
                keymap_get_as_string: load_sym(handle, c"xkb_keymap_get_as_string")?,
                keymap_unref: load_sym(handle, c"xkb_keymap_unref")?,
                keymap_num_layouts: load_sym(handle, c"xkb_keymap_num_layouts")?,
                keymap_layout_get_name: load_sym(handle, c"xkb_keymap_layout_get_name")?,
                state_new: load_sym(handle, c"xkb_state_new")?,
                state_unref: load_sym(handle, c"xkb_state_unref")?,
                state_update_key: load_sym(handle, c"xkb_state_update_key")?,
                state_update_mask: load_sym(handle, c"xkb_state_update_mask")?,
                state_serialize_mods: load_sym(handle, c"xkb_state_serialize_mods")?,
                state_serialize_layout: load_sym(handle, c"xkb_state_serialize_layout")?,
                state_led_name_is_active: load_sym(handle, c"xkb_state_led_name_is_active")?,
                state_mod_name_is_active: load_sym(handle, c"xkb_state_mod_name_is_active")?,
                state_key_get_one_sym: load_sym(handle, c"xkb_state_key_get_one_sym")?,
                state_key_get_utf8: load_sym(handle, c"xkb_state_key_get_utf8")?,
                state_get_keymap: load_sym(handle, c"xkb_state_get_keymap")?,
                keymap_num_layouts_for_key: load_sym(handle, c"xkb_keymap_num_layouts_for_key")?,
                keymap_key_get_syms_by_level: load_sym(
                    handle,
                    c"xkb_keymap_key_get_syms_by_level",
                )?,
                keysym_to_utf32: load_sym(handle, c"xkb_keysym_to_utf32")?,
                compose_table_new_from_locale: load_sym(
                    handle,
                    c"xkb_compose_table_new_from_locale",
                )?,
                compose_table_unref: load_sym(handle, c"xkb_compose_table_unref")?,
                compose_state_new: load_sym(handle, c"xkb_compose_state_new")?,
                compose_state_unref: load_sym(handle, c"xkb_compose_state_unref")?,
                compose_state_feed: load_sym(handle, c"xkb_compose_state_feed")?,
                compose_state_get_status: load_sym(handle, c"xkb_compose_state_get_status")?,
                compose_state_get_utf8: load_sym(handle, c"xkb_compose_state_get_utf8")?,
                compose_state_reset: load_sym(handle, c"xkb_compose_state_reset")?,
            })
        }
    });
    res.as_ref()
        .map_err(|msg| io::Error::new(io::ErrorKind::NotFound, msg.clone()))
}

fn new_context(api: &XkbApi) -> io::Result<*mut c_void> {
    // SAFETY: `XKB_CONTEXT_NO_FLAGS` is valid.
    let ctx = unsafe { (api.context_new)(XKB_CONTEXT_NO_FLAGS) };
    if ctx.is_null() {
        return Err(io::Error::other("xkb_context_new failed"));
    }
    // SAFETY: `ctx` is a valid context pointer.
    unsafe { (api.context_set_log_level)(ctx, XKB_LOG_LEVEL_CRITICAL) };
    Ok(ctx)
}

fn opt_cstr(value: Option<&str>) -> io::Result<Option<CString>> {
    match value {
        Some(s) if !s.is_empty() => CString::new(s)
            .map(Some)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in XKB rule name")),
        _ => Ok(None),
    }
}

/// A compiled XKB keymap.
pub struct Keymap {
    api: &'static XkbApi,
    ctx: *mut c_void,
    raw: *mut c_void,
}

// SAFETY: `Keymap` owns its `xkb_context` and `xkb_keymap` references; they
// are not shared concurrently without external synchronization.
unsafe impl Send for Keymap {}

impl Drop for Keymap {
    fn drop(&mut self) {
        // SAFETY: both pointers were created by libxkbcommon and are released once.
        unsafe {
            (self.api.keymap_unref)(self.raw);
            (self.api.context_unref)(self.ctx);
        }
    }
}

impl Keymap {
    pub fn from_names(names: &RuleNames<'_>) -> io::Result<Self> {
        let api = api()?;
        let rules = opt_cstr(names.rules)?;
        let model = opt_cstr(names.model)?;
        let layout = opt_cstr(names.layout)?;
        let variant = opt_cstr(names.variant)?;
        let options = opt_cstr(names.options)?;
        let ctx = new_context(api)?;
        let raw_names = XkbRuleNamesC {
            rules: rules.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            model: model.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            layout: layout.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            variant: variant.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            options: options.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        };
        // SAFETY: `ctx` and `raw_names` (with all referenced CStrings) are valid for the call.
        let raw =
            unsafe { (api.keymap_new_from_names)(ctx, &raw_names, XKB_KEYMAP_COMPILE_NO_FLAGS) };
        if raw.is_null() {
            // SAFETY: `ctx` was created above and must be unreffed on error.
            unsafe { (api.context_unref)(ctx) };
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "xkb_keymap_new_from_names failed",
            ));
        }
        Ok(Self { api, ctx, raw })
    }

    pub fn from_string(text: &str) -> io::Result<Self> {
        let api = api()?;
        let trimmed = text.trim_end_matches('\0');
        let ctext = CString::new(trimmed)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in keymap"))?;
        let ctx = new_context(api)?;
        // SAFETY: `ctx` and `ctext` are valid for the call.
        let raw = unsafe {
            (api.keymap_new_from_string)(
                ctx,
                ctext.as_ptr(),
                XKB_KEYMAP_FORMAT_TEXT_V1,
                XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        if raw.is_null() {
            // SAFETY: `ctx` was created above.
            unsafe { (api.context_unref)(ctx) };
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "xkb_keymap_new_from_string failed",
            ));
        }
        Ok(Self { api, ctx, raw })
    }

    /// Serializes the keymap in `XKB_KEYMAP_FORMAT_TEXT_V1` format, with a
    /// trailing NUL byte as required by `wl_keyboard.keymap`.
    pub fn to_string(&self) -> io::Result<String> {
        // SAFETY: `self.raw` is a live `xkb_keymap`.
        let ptr = unsafe { (self.api.keymap_get_as_string)(self.raw, XKB_KEYMAP_FORMAT_TEXT_V1) };
        if ptr.is_null() {
            return Err(io::Error::other("xkb_keymap_get_as_string failed"));
        }
        // SAFETY: libxkbcommon returns a NUL-terminated malloc'd UTF-8 string.
        let text = unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .map(|s| format!("{s}\0"))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 XKB keymap"));
        // SAFETY: `ptr` was allocated by libxkbcommon with libc `malloc`.
        unsafe { ffi::free(ptr.cast()) };
        text
    }

    pub fn num_layouts(&self) -> u32 {
        // SAFETY: `self.raw` is a live `xkb_keymap`.
        unsafe { (self.api.keymap_num_layouts)(self.raw) }
    }

    pub fn layout_name(&self, index: u32) -> Option<String> {
        // SAFETY: `self.raw` is a live `xkb_keymap`.
        let ptr = unsafe { (self.api.keymap_layout_get_name)(self.raw, index) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: libxkbcommon returns a NUL-terminated string owned by the keymap.
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .ok()
            .map(str::to_owned)
    }

    pub fn new_state(&self) -> io::Result<State> {
        // SAFETY: `self.raw` is a live `xkb_keymap`; `xkb_state_new` refs it internally.
        let raw = unsafe { (self.api.state_new)(self.raw) };
        if raw.is_null() {
            return Err(io::Error::other("xkb_state_new failed"));
        }
        Ok(State { api: self.api, raw })
    }

    pub fn new_compose(&self, locale: &str) -> io::Result<ComposeState> {
        let locale = CString::new(locale)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in locale"))?;
        // SAFETY: `self.ctx` and `locale` are valid for the call.
        let table = unsafe {
            (self.api.compose_table_new_from_locale)(
                self.ctx,
                locale.as_ptr(),
                XKB_COMPOSE_COMPILE_NO_FLAGS,
            )
        };
        if table.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no XKB Compose table for locale",
            ));
        }
        // SAFETY: `table` is a valid `xkb_compose_table`.
        let raw = unsafe { (self.api.compose_state_new)(table, XKB_COMPOSE_STATE_NO_FLAGS) };
        // SAFETY: `xkb_compose_state_new` retains its own reference to `table`.
        unsafe { (self.api.compose_table_unref)(table) };
        if raw.is_null() {
            return Err(io::Error::other("xkb_compose_state_new failed"));
        }
        Ok(ComposeState { api: self.api, raw })
    }
}

/// Live XKB keyboard state (modifiers, layout group, LEDs, and key translation).
pub struct State {
    api: &'static XkbApi,
    raw: *mut c_void,
}

// SAFETY: `State` owns its `xkb_state` reference exclusively.
unsafe impl Send for State {}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `xkb_state_new`.
        unsafe { (self.api.state_unref)(self.raw) };
    }
}

impl State {
    /// Applies one evdev key transition; returns `true` when modifiers,
    /// layout group, or LEDs changed.
    pub fn update_key(&mut self, evdev_key: u32, pressed: bool) -> bool {
        let Some(keycode) = evdev_key.checked_add(EVDEV_OFFSET) else {
            return false;
        };
        let dir = if pressed { XKB_KEY_DOWN } else { XKB_KEY_UP };
        // SAFETY: `self.raw` is a live `xkb_state`.
        let changed = unsafe { (self.api.state_update_key)(self.raw, keycode, dir) };
        changed != 0
    }

    pub fn update_mask(
        &mut self,
        depressed: u32,
        latched: u32,
        locked: u32,
        depressed_layout: u32,
        latched_layout: u32,
        locked_layout: u32,
    ) {
        // SAFETY: `self.raw` is a live `xkb_state`.
        unsafe {
            (self.api.state_update_mask)(
                self.raw,
                depressed,
                latched,
                locked,
                depressed_layout,
                latched_layout,
                locked_layout,
            );
        }
    }

    /// Switches the locked layout group while preserving all modifier masks.
    pub fn set_locked_layout(&mut self, group: u32) {
        let mods = self.modifiers();
        // SAFETY: `self.raw` is a live `xkb_state`.
        let depressed_layout =
            unsafe { (self.api.state_serialize_layout)(self.raw, XKB_STATE_LAYOUT_DEPRESSED) };
        // SAFETY: `self.raw` is a live `xkb_state`.
        let latched_layout =
            unsafe { (self.api.state_serialize_layout)(self.raw, XKB_STATE_LAYOUT_LATCHED) };
        self.update_mask(
            mods.depressed,
            mods.latched,
            mods.locked,
            depressed_layout,
            latched_layout,
            group,
        );
    }

    pub fn modifiers(&self) -> ModifiersState {
        // SAFETY: `self.raw` is a live `xkb_state`.
        unsafe {
            ModifiersState {
                depressed: (self.api.state_serialize_mods)(self.raw, XKB_STATE_MODS_DEPRESSED),
                latched: (self.api.state_serialize_mods)(self.raw, XKB_STATE_MODS_LATCHED),
                locked: (self.api.state_serialize_mods)(self.raw, XKB_STATE_MODS_LOCKED),
                group: (self.api.state_serialize_layout)(self.raw, XKB_STATE_LAYOUT_EFFECTIVE),
            }
        }
    }

    pub fn leds(&self) -> KeyboardLeds {
        // SAFETY: `self.raw` is a live `xkb_state` and LED names are NUL-terminated.
        unsafe {
            KeyboardLeds {
                num_lock: (self.api.state_led_name_is_active)(self.raw, c"Num Lock".as_ptr()) > 0,
                caps_lock: (self.api.state_led_name_is_active)(self.raw, c"Caps Lock".as_ptr()) > 0,
                scroll_lock: (self.api.state_led_name_is_active)(self.raw, c"Scroll Lock".as_ptr())
                    > 0,
            }
        }
    }

    pub fn mod_active(&self, name: &str) -> bool {
        let Ok(cname) = CString::new(name) else {
            return false;
        };
        // SAFETY: `self.raw` is a live `xkb_state` and `cname` is NUL-terminated.
        unsafe {
            (self.api.state_mod_name_is_active)(self.raw, cname.as_ptr(), XKB_STATE_MODS_EFFECTIVE)
                > 0
        }
    }

    pub fn key_sym(&self, evdev_key: u32) -> u32 {
        let Some(keycode) = evdev_key.checked_add(EVDEV_OFFSET) else {
            return 0;
        };
        // SAFETY: `self.raw` is a live `xkb_state`.
        unsafe { (self.api.state_key_get_one_sym)(self.raw, keycode) }
    }

    pub fn key_utf8(&self, evdev_key: u32) -> Option<String> {
        let keycode = evdev_key.checked_add(EVDEV_OFFSET)?;
        let mut buf = [0u8; 64];
        // SAFETY: `self.raw` is a live `xkb_state` and `buf` is writable for `buf.len()` bytes.
        let len = unsafe {
            (self.api.state_key_get_utf8)(
                self.raw,
                keycode,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            )
        };
        if len <= 0 {
            return None;
        }
        let len = (len as usize).min(buf.len().saturating_sub(1));
        std::str::from_utf8(&buf[..len])
            .ok()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// The character evdev key `evdev_key` gives at shift `level` (0 is the
    /// base level) of `layout`, whatever the current modifiers and group.
    /// `None` when the key has no such layout or level, or the level holds no
    /// single printable keysym.
    pub fn key_level_char(&self, evdev_key: u32, layout: u32, level: u32) -> Option<char> {
        let keycode = evdev_key.checked_add(EVDEV_OFFSET)?;
        // SAFETY: `self.raw` is a live `xkb_state`; the keymap it returns is
        // borrowed for as long as the state lives.
        let keymap = unsafe { (self.api.state_get_keymap)(self.raw) };
        if keymap.is_null() {
            return None;
        }
        // SAFETY: `keymap` is live (above).
        if layout >= unsafe { (self.api.keymap_num_layouts_for_key)(keymap, keycode) } {
            return None;
        }
        let mut syms: *const u32 = ptr::null();
        // SAFETY: `keymap` is live, and `syms` is a valid out-pointer.
        let count = unsafe {
            (self.api.keymap_key_get_syms_by_level)(keymap, keycode, layout, level, &mut syms)
        };
        if count != 1 || syms.is_null() {
            return None;
        }
        // SAFETY: libxkbcommon returned one keysym at `syms`, owned by the keymap.
        let sym = unsafe { *syms };
        // SAFETY: a pure function of its argument.
        let code = unsafe { (self.api.keysym_to_utf32)(sym) };
        char::from_u32(code).filter(|c| *c != '\0' && !c.is_control())
    }

    /// Unused constant guard so `XKB_STATE_LEDS` stays documented alongside the other masks.
    #[allow(dead_code)]
    const _LEDS_MASK: u32 = XKB_STATE_LEDS | XKB_STATE_LAYOUT_LOCKED;
}

/// XKB Compose state machine for dead keys and Compose sequences.
pub struct ComposeState {
    api: &'static XkbApi,
    raw: *mut c_void,
}

// SAFETY: `ComposeState` owns its `xkb_compose_state` reference exclusively.
unsafe impl Send for ComposeState {}

impl Drop for ComposeState {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `xkb_compose_state_new`.
        unsafe { (self.api.compose_state_unref)(self.raw) };
    }
}

impl ComposeState {
    pub fn feed(&mut self, keysym: u32) -> ComposeStatus {
        // SAFETY: `self.raw` is a live `xkb_compose_state`.
        unsafe { (self.api.compose_state_feed)(self.raw, keysym) };
        // SAFETY: `self.raw` is a live `xkb_compose_state`.
        let status = unsafe { (self.api.compose_state_get_status)(self.raw) };
        match status {
            XKB_COMPOSE_COMPOSING => ComposeStatus::Composing,
            XKB_COMPOSE_COMPOSED => {
                let mut buf = [0u8; 64];
                // SAFETY: `self.raw` is live and `buf` is writable for `buf.len()` bytes.
                let len = unsafe {
                    (self.api.compose_state_get_utf8)(
                        self.raw,
                        buf.as_mut_ptr().cast::<c_char>(),
                        buf.len(),
                    )
                };
                // SAFETY: reset after consuming a completed sequence.
                unsafe { (self.api.compose_state_reset)(self.raw) };
                if len > 0 {
                    let len = (len as usize).min(buf.len().saturating_sub(1));
                    if let Ok(text) = std::str::from_utf8(&buf[..len])
                        && !text.is_empty()
                    {
                        return ComposeStatus::Composed(text.to_owned());
                    }
                }
                ComposeStatus::Nothing
            }
            XKB_COMPOSE_CANCELLED => {
                // SAFETY: reset after a cancelled sequence.
                unsafe { (self.api.compose_state_reset)(self.raw) };
                ComposeStatus::Cancelled
            }
            XKB_COMPOSE_NOTHING => ComposeStatus::Nothing,
            _ => ComposeStatus::Nothing,
        }
    }

    pub fn reset(&mut self) {
        // SAFETY: `self.raw` is a live `xkb_compose_state`.
        unsafe { (self.api.compose_state_reset)(self.raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_international_layouts_variants_and_altgr() {
        // German layout: Y and Z swapped, AltGr+Q = '@', AltGr+E = '€'.
        let de = Keymap::from_names(&RuleNames {
            layout: Some("de"),
            ..RuleNames::default()
        })
        .expect("compile de keymap");
        assert_eq!(de.num_layouts(), 1);
        let text = de.to_string().expect("serialize de keymap");
        assert!(text.ends_with('\0'));
        assert!(text.contains("xkb_keymap"));

        // Round-trip through `from_string` (as Wayland clients do).
        let parsed = Keymap::from_string(&text).expect("parse serialized keymap");
        let mut state = parsed.new_state().expect("new state");
        // Evdev 21 = Y key on US -> 'z' on German; Evdev 44 = Z key on US -> 'y' on German.
        assert_eq!(state.key_utf8(21).as_deref(), Some("z"));
        assert_eq!(state.key_utf8(44).as_deref(), Some("y"));
        // Hold Right Alt (evdev 100 = AltGr / ISO_Level3_Shift): Q (16) -> '@', E (18) -> '€'.
        assert!(state.update_key(100, true));
        assert_eq!(state.key_utf8(16).as_deref(), Some("@"));
        assert_eq!(state.key_utf8(18).as_deref(), Some("€"));
        state.update_key(100, false);

        // Variant: US Dvorak maps evdev 30 ('a') to 'a' and evdev 31 ('s') to 'o'.
        let dvorak = Keymap::from_names(&RuleNames {
            layout: Some("us"),
            variant: Some("dvorak"),
            ..RuleNames::default()
        })
        .expect("compile us(dvorak)");
        let dv_state = dvorak.new_state().expect("dvorak state");
        assert_eq!(dv_state.key_utf8(31).as_deref(), Some("o"));
    }

    #[test]
    fn dead_keys_and_compose_sequences_produce_accented_utf8() {
        let intl = Keymap::from_names(&RuleNames {
            layout: Some("us"),
            variant: Some("intl"),
            ..RuleNames::default()
        })
        .expect("compile us(intl)");
        let state = intl.new_state().expect("intl state");
        let mut compose = intl
            .new_compose("en_US.UTF-8")
            .or_else(|_| intl.new_compose("C.UTF-8"))
            .expect("compose table");

        // On us(intl), evdev 40 (apostrophe) is dead_acute.
        let dead_acute = state.key_sym(40);
        assert_eq!(compose.feed(dead_acute), ComposeStatus::Composing);
        let sym_e = state.key_sym(18);
        assert_eq!(compose.feed(sym_e), ComposeStatus::Composed("é".to_owned()));

        // Multi_key (Compose, 0xff20) + '~' (0x007e) + 'n' (0x006e) -> 'ñ'.
        assert_eq!(compose.feed(0xff20), ComposeStatus::Composing);
        assert_eq!(compose.feed(0x007e), ComposeStatus::Composing);
        assert_eq!(
            compose.feed(0x006e),
            ComposeStatus::Composed("ñ".to_owned())
        );
    }

    #[test]
    fn multi_layout_switching_changes_active_group() {
        let multi = Keymap::from_names(&RuleNames {
            layout: Some("us,de"),
            ..RuleNames::default()
        })
        .expect("compile us,de");
        assert_eq!(multi.num_layouts(), 2);
        let mut state = multi.new_state().expect("multi state");
        assert_eq!(state.modifiers().group, 0);
        assert_eq!(state.key_utf8(21).as_deref(), Some("y"));
        state.set_locked_layout(1);
        assert_eq!(state.modifiers().group, 1);
        assert_eq!(state.key_utf8(21).as_deref(), Some("z"));
    }

    #[test]
    fn rejects_invalid_rule_names_and_overflowing_keycodes() {
        assert!(
            Keymap::from_names(&RuleNames {
                layout: Some("us\0de"),
                ..RuleNames::default()
            })
            .is_err()
        );
        let keymap = Keymap::from_names(&RuleNames {
            layout: Some("us"),
            ..RuleNames::default()
        })
        .expect("compile us");
        let mut state = keymap.new_state().expect("state");
        assert!(!state.update_key(u32::MAX, true));
        assert_eq!(state.key_sym(u32::MAX), 0);
        assert_eq!(state.key_utf8(u32::MAX), None);
    }
}
