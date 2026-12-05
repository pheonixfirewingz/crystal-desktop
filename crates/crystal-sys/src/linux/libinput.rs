//! Runtime-loaded `libinput.so.10` + `libudev.so.1` seat input backend.
//!
//! Nothing outside `crate::linux` names libinput or udev symbols; callers use
//! [`crate::input::InputSession`]. Loaded on first use via `dlopen` so the
//! workspace needs no C link dependencies.

use super::ffi;
use crate::input::{InputConfig, KeyboardLeds, SeatEvent};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::OnceLock;

/// Wayland scroll distance (logical pixels) of one mouse-wheel detent (v120 = 120).
const WHEEL_STEP: f64 = 15.0;

// `enum libinput_event_type`
const LIBINPUT_EVENT_DEVICE_ADDED: u32 = 1;
const LIBINPUT_EVENT_DEVICE_REMOVED: u32 = 2;
const LIBINPUT_EVENT_KEYBOARD_KEY: u32 = 300;
const LIBINPUT_EVENT_POINTER_MOTION: u32 = 400;
const LIBINPUT_EVENT_POINTER_BUTTON: u32 = 402;
const LIBINPUT_EVENT_POINTER_SCROLL_WHEEL: u32 = 404;
const LIBINPUT_EVENT_POINTER_SCROLL_FINGER: u32 = 405;
const LIBINPUT_EVENT_POINTER_SCROLL_CONTINUOUS: u32 = 406;

// `enum libinput_key_state` / `enum libinput_button_state`
const LIBINPUT_STATE_PRESSED: u32 = 1;

// `enum libinput_pointer_axis`
const LIBINPUT_POINTER_AXIS_SCROLL_VERTICAL: u32 = 0;
const LIBINPUT_POINTER_AXIS_SCROLL_HORIZONTAL: u32 = 1;

// `enum libinput_config_tap_state`
const LIBINPUT_CONFIG_TAP_DISABLED: u32 = 0;
const LIBINPUT_CONFIG_TAP_ENABLED: u32 = 1;

// `enum libinput_config_click_method`
const LIBINPUT_CONFIG_CLICK_METHOD_BUTTON_AREAS: u32 = 1 << 0;
const LIBINPUT_CONFIG_CLICK_METHOD_CLICKFINGER: u32 = 1 << 1;

// `enum libinput_config_scroll_method`
const LIBINPUT_CONFIG_SCROLL_NO_SCROLL: u32 = 0;
const LIBINPUT_CONFIG_SCROLL_2FG: u32 = 1 << 0;
const LIBINPUT_CONFIG_SCROLL_EDGE: u32 = 1 << 1;

// `enum libinput_config_dwt_state`
const LIBINPUT_CONFIG_DWT_ENABLED: u32 = 1;

// `enum libinput_device_capability`
const LIBINPUT_DEVICE_CAP_KEYBOARD: u32 = 0;

// `enum libinput_led`
const LIBINPUT_LED_NUM_LOCK: u32 = 1 << 0;
const LIBINPUT_LED_CAPS_LOCK: u32 = 1 << 1;
const LIBINPUT_LED_SCROLL_LOCK: u32 = 1 << 2;

fn led_mask(leds: KeyboardLeds) -> u32 {
    let mut mask = 0;
    if leds.num_lock {
        mask |= LIBINPUT_LED_NUM_LOCK;
    }
    if leds.caps_lock {
        mask |= LIBINPUT_LED_CAPS_LOCK;
    }
    if leds.scroll_lock {
        mask |= LIBINPUT_LED_SCROLL_LOCK;
    }
    mask
}

#[repr(C)]
struct LibinputInterface {
    open_restricted:
        unsafe extern "C" fn(path: *const c_char, flags: c_int, user_data: *mut c_void) -> c_int,
    close_restricted: unsafe extern "C" fn(fd: c_int, user_data: *mut c_void),
}

static INTERFACE: LibinputInterface = LibinputInterface {
    open_restricted,
    close_restricted,
};

unsafe extern "C" fn open_restricted(
    path: *const c_char,
    flags: c_int,
    _user_data: *mut c_void,
) -> c_int {
    // SAFETY: libinput passes a valid NUL-terminated device path.
    match unsafe { ffi::openat(ffi::AT_FDCWD, path, flags | ffi::O_CLOEXEC, 0) } {
        Ok(fd) => fd,
        Err(err) => -err.raw_os_error().unwrap_or(1),
    }
}

unsafe extern "C" fn close_restricted(fd: c_int, _user_data: *mut c_void) {
    // SAFETY: `fd` was returned by `open_restricted` and is now owned by libinput.
    let _ = unsafe { ffi::close(fd) };
}

struct Api {
    udev_new: unsafe extern "C" fn() -> *mut c_void,
    udev_unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    udev_create_context:
        unsafe extern "C" fn(*const LibinputInterface, *mut c_void, *mut c_void) -> *mut c_void,
    udev_assign_seat: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    get_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    dispatch: unsafe extern "C" fn(*mut c_void) -> c_int,
    get_event: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    suspend: unsafe extern "C" fn(*mut c_void),
    resume: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_destroy: unsafe extern "C" fn(*mut c_void),
    event_get_type: unsafe extern "C" fn(*mut c_void) -> u32,
    event_get_device: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_get_keyboard_event: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_keyboard_get_key: unsafe extern "C" fn(*mut c_void) -> u32,
    event_keyboard_get_key_state: unsafe extern "C" fn(*mut c_void) -> u32,
    event_get_pointer_event: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_pointer_get_dx: unsafe extern "C" fn(*mut c_void) -> f64,
    event_pointer_get_dy: unsafe extern "C" fn(*mut c_void) -> f64,
    event_pointer_get_button: unsafe extern "C" fn(*mut c_void) -> u32,
    event_pointer_get_button_state: unsafe extern "C" fn(*mut c_void) -> u32,
    event_pointer_has_axis: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    event_pointer_get_scroll_value: unsafe extern "C" fn(*mut c_void, u32) -> f64,
    event_pointer_get_scroll_value_v120: unsafe extern "C" fn(*mut c_void, u32) -> f64,
    device_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    device_unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    device_get_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    device_has_capability: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    device_led_update: unsafe extern "C" fn(*mut c_void, u32),
    config_tap_get_finger_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    config_tap_set_enabled: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    config_click_get_methods: unsafe extern "C" fn(*mut c_void) -> u32,
    config_click_set_method: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    config_scroll_get_methods: unsafe extern "C" fn(*mut c_void) -> u32,
    config_scroll_set_method: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    config_scroll_has_natural_scroll: unsafe extern "C" fn(*mut c_void) -> c_int,
    config_scroll_set_natural_scroll_enabled: unsafe extern "C" fn(*mut c_void, c_int) -> u32,
    config_dwt_is_available: unsafe extern "C" fn(*mut c_void) -> c_int,
    config_dwt_set_enabled: unsafe extern "C" fn(*mut c_void, u32) -> u32,
}

// SAFETY: `Api` holds only immutable function pointers loaded from process-wide
// shared libraries that stay loaded for the lifetime of the process.
unsafe impl Send for Api {}
// SAFETY: as for `Send`; the pointers are never written after loading.
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    // SAFETY: `handle` is a valid `dlopen` handle and `name` is NUL-terminated.
    let ptr = unsafe { ffi::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        return Err(format!("missing symbol {}", name.to_string_lossy()));
    }
    // SAFETY: `T` is a C function pointer type matching the requested symbol.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

fn load_api() -> io::Result<&'static Api> {
    let loaded = API.get_or_init(|| {
        // SAFETY: `dlopen` receives static NUL-terminated library names.
        let libudev = unsafe { ffi::dlopen(c"libudev.so.1".as_ptr(), ffi::RTLD_NOW) };
        if libudev.is_null() {
            return Err("cannot load libudev.so.1".into());
        }
        // SAFETY: as above.
        let libinput = unsafe { ffi::dlopen(c"libinput.so.10".as_ptr(), ffi::RTLD_NOW) };
        if libinput.is_null() {
            return Err("cannot load libinput.so.10".into());
        }
        // SAFETY: every symbol signature matches `/usr/include/libinput.h` and `libudev.h`.
        unsafe {
            Ok(Api {
                udev_new: load_sym(libudev, c"udev_new")?,
                udev_unref: load_sym(libudev, c"udev_unref")?,
                udev_create_context: load_sym(libinput, c"libinput_udev_create_context")?,
                udev_assign_seat: load_sym(libinput, c"libinput_udev_assign_seat")?,
                unref: load_sym(libinput, c"libinput_unref")?,
                get_fd: load_sym(libinput, c"libinput_get_fd")?,
                dispatch: load_sym(libinput, c"libinput_dispatch")?,
                get_event: load_sym(libinput, c"libinput_get_event")?,
                suspend: load_sym(libinput, c"libinput_suspend")?,
                resume: load_sym(libinput, c"libinput_resume")?,
                event_destroy: load_sym(libinput, c"libinput_event_destroy")?,
                event_get_type: load_sym(libinput, c"libinput_event_get_type")?,
                event_get_device: load_sym(libinput, c"libinput_event_get_device")?,
                event_get_keyboard_event: load_sym(libinput, c"libinput_event_get_keyboard_event")?,
                event_keyboard_get_key: load_sym(libinput, c"libinput_event_keyboard_get_key")?,
                event_keyboard_get_key_state: load_sym(
                    libinput,
                    c"libinput_event_keyboard_get_key_state",
                )?,
                event_get_pointer_event: load_sym(libinput, c"libinput_event_get_pointer_event")?,
                event_pointer_get_dx: load_sym(libinput, c"libinput_event_pointer_get_dx")?,
                event_pointer_get_dy: load_sym(libinput, c"libinput_event_pointer_get_dy")?,
                event_pointer_get_button: load_sym(libinput, c"libinput_event_pointer_get_button")?,
                event_pointer_get_button_state: load_sym(
                    libinput,
                    c"libinput_event_pointer_get_button_state",
                )?,
                event_pointer_has_axis: load_sym(libinput, c"libinput_event_pointer_has_axis")?,
                event_pointer_get_scroll_value: load_sym(
                    libinput,
                    c"libinput_event_pointer_get_scroll_value",
                )?,
                event_pointer_get_scroll_value_v120: load_sym(
                    libinput,
                    c"libinput_event_pointer_get_scroll_value_v120",
                )?,
                device_ref: load_sym(libinput, c"libinput_device_ref")?,
                device_unref: load_sym(libinput, c"libinput_device_unref")?,
                device_get_name: load_sym(libinput, c"libinput_device_get_name")?,
                device_has_capability: load_sym(libinput, c"libinput_device_has_capability")?,
                device_led_update: load_sym(libinput, c"libinput_device_led_update")?,
                config_tap_get_finger_count: load_sym(
                    libinput,
                    c"libinput_device_config_tap_get_finger_count",
                )?,
                config_tap_set_enabled: load_sym(
                    libinput,
                    c"libinput_device_config_tap_set_enabled",
                )?,
                config_click_get_methods: load_sym(
                    libinput,
                    c"libinput_device_config_click_get_methods",
                )?,
                config_click_set_method: load_sym(
                    libinput,
                    c"libinput_device_config_click_set_method",
                )?,
                config_scroll_get_methods: load_sym(
                    libinput,
                    c"libinput_device_config_scroll_get_methods",
                )?,
                config_scroll_set_method: load_sym(
                    libinput,
                    c"libinput_device_config_scroll_set_method",
                )?,
                config_scroll_has_natural_scroll: load_sym(
                    libinput,
                    c"libinput_device_config_scroll_has_natural_scroll",
                )?,
                config_scroll_set_natural_scroll_enabled: load_sym(
                    libinput,
                    c"libinput_device_config_scroll_set_natural_scroll_enabled",
                )?,
                config_dwt_is_available: load_sym(
                    libinput,
                    c"libinput_device_config_dwt_is_available",
                )?,
                config_dwt_set_enabled: load_sym(
                    libinput,
                    c"libinput_device_config_dwt_set_enabled",
                )?,
            })
        }
    });
    loaded
        .as_ref()
        .map_err(|message| io::Error::new(io::ErrorKind::Unsupported, message.clone()))
}

/// Seat-wide input session backed by `libinput` on Linux.
///
/// Discovers keyboards, mice, and touchpads via udev (including hotplug),
/// applies Crystal's touchpad/pointer preferences, and translates events into
/// [`SeatEvent`]s. Touchpad gestures (swipe, pinch, hold) are ignored, and
/// clickpads use software button areas (bottom-left = left click,
/// bottom-right = right click) unless clickfinger is explicitly enabled.
pub struct InputSession {
    api: &'static Api,
    udev: *mut c_void,
    ctx: *mut c_void,
    devices: Vec<*mut c_void>,
    config: InputConfig,
    leds: Option<KeyboardLeds>,
}

impl InputSession {
    /// Opens a libinput session on `seat0` and applies `config` to every
    /// initial device.
    pub fn open(config: InputConfig) -> io::Result<Self> {
        let api = load_api()?;
        // SAFETY: `udev_new` returns a newly allocated udev context or null.
        let udev = unsafe { (api.udev_new)() };
        if udev.is_null() {
            return Err(io::Error::other("udev_new failed"));
        }
        // SAFETY: `INTERFACE` is `'static` and `udev` is valid.
        let ctx = unsafe { (api.udev_create_context)(&INTERFACE, std::ptr::null_mut(), udev) };
        if ctx.is_null() {
            // SAFETY: releases the only reference to `udev`, which is not used again.
            unsafe {
                (api.udev_unref)(udev);
            }
            return Err(io::Error::other("libinput_udev_create_context failed"));
        }
        // SAFETY: `ctx` is valid and `"seat0"` is NUL-terminated.
        let rc = unsafe { (api.udev_assign_seat)(ctx, c"seat0".as_ptr()) };
        if rc != 0 {
            // SAFETY: releases the only references to `ctx` and `udev`, which are not used again.
            unsafe {
                (api.unref)(ctx);
                (api.udev_unref)(udev);
            }
            return Err(io::Error::other("libinput_udev_assign_seat(seat0) failed"));
        }
        let mut session = Self {
            api,
            udev,
            ctx,
            devices: Vec::new(),
            config,
            leds: None,
        };
        // Drain initial DEVICE_ADDED events so every device is configured
        // before the first input arrives.
        let mut discard = Vec::new();
        session.read(&mut discard)?;
        Ok(session)
    }

    /// Number of input devices currently attached to the seat.
    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    /// Human-readable names of currently attached input devices.
    pub fn device_names(&self) -> Vec<String> {
        self.devices
            .iter()
            .map(|&dev| {
                // SAFETY: every pointer in `self.devices` is a live retained `libinput_device`.
                let ptr = unsafe { (self.api.device_get_name)(dev) };
                if ptr.is_null() {
                    String::new()
                } else {
                    // SAFETY: libinput returns a NUL-terminated name owned by the live device.
                    unsafe { CStr::from_ptr(ptr) }
                        .to_string_lossy()
                        .into_owned()
                }
            })
            .collect()
    }

    /// Updates pointer/touchpad preferences and reapplies them to every
    /// attached device immediately.
    pub fn configure(&mut self, config: InputConfig) {
        self.config = config;
        for &dev in &self.devices {
            self.configure_device(dev);
        }
    }

    /// Updates keyboard indicator LEDs (Caps Lock, Num Lock, Scroll Lock) on
    /// every attached keyboard device and remembers the state for hotplugged
    /// keyboards and session resumes.
    pub fn set_leds(&mut self, leds: KeyboardLeds) {
        self.leds = Some(leds);
        for &dev in &self.devices {
            self.apply_leds_device(dev);
        }
    }

    /// Suspends the session (closes input device fds) while another VT is active.
    pub fn suspend(&mut self) {
        // SAFETY: `self.ctx` is a valid libinput context.
        unsafe {
            (self.api.suspend)(self.ctx);
        }
    }

    /// Resumes the session after switching back to this VT, discarding any
    /// stale queued events while reconfiguring reopened devices.
    pub fn resume(&mut self) -> io::Result<()> {
        // SAFETY: `self.ctx` is a valid libinput context.
        let rc = unsafe { (self.api.resume)(self.ctx) };
        if rc != 0 {
            return Err(io::Error::other("libinput_resume failed"));
        }
        let mut discard = Vec::new();
        self.read(&mut discard)?;
        for &dev in &self.devices {
            self.apply_leds_device(dev);
        }
        Ok(())
    }

    /// Dispatches pending kernel input and appends translated events to `out`.
    pub fn read(&mut self, out: &mut Vec<SeatEvent>) -> io::Result<()> {
        // SAFETY: `self.ctx` is a valid libinput context.
        let rc = unsafe { (self.api.dispatch)(self.ctx) };
        if rc < 0 {
            return Err(io::Error::from_raw_os_error(-rc));
        }
        loop {
            // SAFETY: `self.ctx` is valid; returns null when the queue is empty.
            let event = unsafe { (self.api.get_event)(self.ctx) };
            if event.is_null() {
                break;
            }
            self.handle_event(event, out);
            // SAFETY: `event` was returned by `libinput_get_event`.
            unsafe {
                (self.api.event_destroy)(event);
            }
        }
        Ok(())
    }

    fn handle_event(&mut self, event: *mut c_void, out: &mut Vec<SeatEvent>) {
        // SAFETY: `event` is a valid non-null `libinput_event`.
        let kind = unsafe { (self.api.event_get_type)(event) };
        match kind {
            LIBINPUT_EVENT_DEVICE_ADDED => {
                // SAFETY: `event` is a device event.
                let dev = unsafe { (self.api.event_get_device)(event) };
                if !dev.is_null() {
                    if !self.devices.contains(&dev) {
                        // SAFETY: retaining a reference for `self.devices`.
                        unsafe {
                            (self.api.device_ref)(dev);
                        }
                        self.devices.push(dev);
                    }
                    self.configure_device(dev);
                    self.apply_leds_device(dev);
                }
            }
            LIBINPUT_EVENT_DEVICE_REMOVED => {
                // SAFETY: `event` is a device event.
                let dev = unsafe { (self.api.event_get_device)(event) };
                if let Some(index) = self.devices.iter().position(|&d| d == dev) {
                    let removed = self.devices.swap_remove(index);
                    // SAFETY: releasing the reference acquired on `DEVICE_ADDED`.
                    unsafe {
                        (self.api.device_unref)(removed);
                    }
                }
            }
            LIBINPUT_EVENT_KEYBOARD_KEY => {
                // SAFETY: `event` is a keyboard event.
                let kb = unsafe { (self.api.event_get_keyboard_event)(event) };
                // SAFETY: `kb` is the keyboard view of the live `event`.
                let key = unsafe { (self.api.event_keyboard_get_key)(kb) };
                // SAFETY: as above.
                let state = unsafe { (self.api.event_keyboard_get_key_state)(kb) };
                if let Ok(code) = u16::try_from(key) {
                    out.push(SeatEvent::Key {
                        key: code,
                        pressed: state == LIBINPUT_STATE_PRESSED,
                    });
                }
            }
            LIBINPUT_EVENT_POINTER_MOTION => {
                // SAFETY: `event` is a pointer motion event.
                let ptr = unsafe { (self.api.event_get_pointer_event)(event) };
                // SAFETY: `ptr` is the pointer view of the live `event`.
                let dx = unsafe { (self.api.event_pointer_get_dx)(ptr) };
                // SAFETY: as above.
                let dy = unsafe { (self.api.event_pointer_get_dy)(ptr) };
                out.push(SeatEvent::PointerMotion { dx, dy });
            }
            LIBINPUT_EVENT_POINTER_BUTTON => {
                // SAFETY: `event` is a pointer button event.
                let ptr = unsafe { (self.api.event_get_pointer_event)(event) };
                // SAFETY: `ptr` is the pointer view of the live `event`.
                let button = unsafe { (self.api.event_pointer_get_button)(ptr) };
                // SAFETY: as above.
                let state = unsafe { (self.api.event_pointer_get_button_state)(ptr) };
                out.push(SeatEvent::PointerButton {
                    button,
                    pressed: state == LIBINPUT_STATE_PRESSED,
                });
            }
            LIBINPUT_EVENT_POINTER_SCROLL_WHEEL => {
                // SAFETY: `event` is a pointer scroll-wheel event.
                let ptr = unsafe { (self.api.event_get_pointer_event)(event) };
                for axis in [
                    LIBINPUT_POINTER_AXIS_SCROLL_VERTICAL,
                    LIBINPUT_POINTER_AXIS_SCROLL_HORIZONTAL,
                ] {
                    // SAFETY: `ptr` is the pointer view of the live `event`.
                    if unsafe { (self.api.event_pointer_has_axis)(ptr, axis) } != 0 {
                        let v120 =
                            // SAFETY: `ptr` is live and reports this axis.
                            unsafe { (self.api.event_pointer_get_scroll_value_v120)(ptr, axis) };
                        let value = (v120 / 120.0) * WHEEL_STEP;
                        if value != 0.0 {
                            out.push(SeatEvent::PointerAxis { axis, value });
                        }
                    }
                }
            }
            LIBINPUT_EVENT_POINTER_SCROLL_FINGER if self.config.two_finger_scroll => {
                self.push_scroll_axes(event, out);
            }
            LIBINPUT_EVENT_POINTER_SCROLL_CONTINUOUS => {
                self.push_scroll_axes(event, out);
            }
            // Gestures (swipe, pinch, hold), touch, deprecated legacy POINTER_AXIS,
            // and switches are ignored.
            _ => {}
        }
    }

    fn push_scroll_axes(&self, event: *mut c_void, out: &mut Vec<SeatEvent>) {
        // SAFETY: caller only invokes this on pointer scroll events.
        let ptr = unsafe { (self.api.event_get_pointer_event)(event) };
        for axis in [
            LIBINPUT_POINTER_AXIS_SCROLL_VERTICAL,
            LIBINPUT_POINTER_AXIS_SCROLL_HORIZONTAL,
        ] {
            // SAFETY: `ptr` is the pointer view of the live `event`.
            if unsafe { (self.api.event_pointer_has_axis)(ptr, axis) } != 0 {
                // SAFETY: `ptr` is live and reports this axis.
                let value = unsafe { (self.api.event_pointer_get_scroll_value)(ptr, axis) };
                if value != 0.0 {
                    out.push(SeatEvent::PointerAxis { axis, value });
                }
            }
        }
    }

    fn apply_leds_device(&self, dev: *mut c_void) {
        let Some(leds) = self.leds else {
            return;
        };
        // SAFETY: `dev` is a valid `libinput_device`.
        unsafe {
            if (self.api.device_has_capability)(dev, LIBINPUT_DEVICE_CAP_KEYBOARD) != 0 {
                (self.api.device_led_update)(dev, led_mask(leds));
            }
        }
    }

    fn configure_device(&self, dev: *mut c_void) {
        // SAFETY: `dev` is a valid `libinput_device`.
        unsafe {
            // Tap-to-click (on by default).
            if (self.api.config_tap_get_finger_count)(dev) > 0 {
                let state = if self.config.tap_to_click {
                    LIBINPUT_CONFIG_TAP_ENABLED
                } else {
                    LIBINPUT_CONFIG_TAP_DISABLED
                };
                let _ = (self.api.config_tap_set_enabled)(dev, state);
            }
            // Clickpad click method: software button areas (bottom-left = left,
            // bottom-right = right) by default, or clickfinger if opted in.
            let click_methods = (self.api.config_click_get_methods)(dev);
            if self.config.clickfinger
                && (click_methods & LIBINPUT_CONFIG_CLICK_METHOD_CLICKFINGER) != 0
            {
                let _ = (self.api.config_click_set_method)(
                    dev,
                    LIBINPUT_CONFIG_CLICK_METHOD_CLICKFINGER,
                );
            } else if (click_methods & LIBINPUT_CONFIG_CLICK_METHOD_BUTTON_AREAS) != 0 {
                let _ = (self.api.config_click_set_method)(
                    dev,
                    LIBINPUT_CONFIG_CLICK_METHOD_BUTTON_AREAS,
                );
            }
            // Touchpad scroll method: off by default so multi-finger gestures
            // are ignored; physical mouse scroll wheels are unaffected.
            let scroll_methods = (self.api.config_scroll_get_methods)(dev);
            if self.config.two_finger_scroll && (scroll_methods & LIBINPUT_CONFIG_SCROLL_2FG) != 0 {
                let _ = (self.api.config_scroll_set_method)(dev, LIBINPUT_CONFIG_SCROLL_2FG);
            } else if (scroll_methods & (LIBINPUT_CONFIG_SCROLL_2FG | LIBINPUT_CONFIG_SCROLL_EDGE))
                != 0
            {
                let _ = (self.api.config_scroll_set_method)(dev, LIBINPUT_CONFIG_SCROLL_NO_SCROLL);
            }
            // Natural scrolling.
            if (self.api.config_scroll_has_natural_scroll)(dev) != 0 {
                let _ = (self.api.config_scroll_set_natural_scroll_enabled)(
                    dev,
                    c_int::from(self.config.natural_scroll),
                );
            }
            // Disable-while-typing on built-in touchpads.
            if (self.api.config_dwt_is_available)(dev) != 0 {
                let _ = (self.api.config_dwt_set_enabled)(dev, LIBINPUT_CONFIG_DWT_ENABLED);
            }
        }
    }
}

impl AsFd for InputSession {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: `self.ctx` is valid and `libinput_get_fd` returns an fd owned
        // by `self.ctx` for the lifetime of `self`.
        unsafe { BorrowedFd::borrow_raw((self.api.get_fd)(self.ctx)) }
    }
}

impl Drop for InputSession {
    fn drop(&mut self) {
        // SAFETY: release all retained device references before tearing down
        // the libinput and udev contexts.
        unsafe {
            for dev in self.devices.drain(..) {
                (self.api.device_unref)(dev);
            }
            (self.api.unref)(self.ctx);
            (self.api.udev_unref)(self.udev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn led_mask_matches_libinput_enum() {
        assert_eq!(led_mask(KeyboardLeds::default()), 0);
        assert_eq!(
            led_mask(KeyboardLeds {
                num_lock: true,
                caps_lock: false,
                scroll_lock: false,
            }),
            LIBINPUT_LED_NUM_LOCK
        );
        assert_eq!(
            led_mask(KeyboardLeds {
                num_lock: false,
                caps_lock: true,
                scroll_lock: false,
            }),
            LIBINPUT_LED_CAPS_LOCK
        );
        assert_eq!(
            led_mask(KeyboardLeds {
                num_lock: true,
                caps_lock: true,
                scroll_lock: true,
            }),
            LIBINPUT_LED_NUM_LOCK | LIBINPUT_LED_CAPS_LOCK | LIBINPUT_LED_SCROLL_LOCK
        );
    }

    #[test]
    fn loads_libinput_and_opens_session() {
        let api = load_api().expect("libinput.so.10 and libudev.so.1 should load on Linux");
        let _ = api;
        let mut session =
            InputSession::open(InputConfig::default()).expect("libinput seat0 session should open");
        let _fd = session.as_fd();
        let mut events = Vec::new();
        session.read(&mut events).unwrap();
        session.configure(InputConfig {
            natural_scroll: true,
            two_finger_scroll: false,
            tap_to_click: false,
            clickfinger: false,
        });
    }
}
