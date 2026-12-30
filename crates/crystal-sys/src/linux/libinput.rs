//! Runtime-loaded `libinput.so.10` + `libudev.so.1` seat input backend.
//!
//! Nothing outside `crate::linux` names libinput or udev symbols; callers use
//! [`crate::input::InputSession`]. Loaded on first use via `dlopen` so the
//! workspace needs no C link dependencies.

use super::ffi;
use crate::input::{
    Gesture, InputConfig, KeyboardLeds, ScrollSource, SeatEvent, TabletAxes, TabletEvent,
    TabletTool, TabletToolKind, tablet_axis,
};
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
const LIBINPUT_EVENT_TOUCH_DOWN: u32 = 500;
const LIBINPUT_EVENT_TOUCH_UP: u32 = 501;
const LIBINPUT_EVENT_TOUCH_MOTION: u32 = 502;
const LIBINPUT_EVENT_TOUCH_CANCEL: u32 = 503;
const LIBINPUT_EVENT_TOUCH_FRAME: u32 = 504;
const LIBINPUT_EVENT_TABLET_TOOL_AXIS: u32 = 600;
const LIBINPUT_EVENT_TABLET_TOOL_PROXIMITY: u32 = 601;
const LIBINPUT_EVENT_TABLET_TOOL_TIP: u32 = 602;
const LIBINPUT_EVENT_TABLET_TOOL_BUTTON: u32 = 603;
const LIBINPUT_EVENT_GESTURE_SWIPE_BEGIN: u32 = 800;
const LIBINPUT_EVENT_GESTURE_SWIPE_UPDATE: u32 = 801;
const LIBINPUT_EVENT_GESTURE_SWIPE_END: u32 = 802;
const LIBINPUT_EVENT_GESTURE_PINCH_BEGIN: u32 = 803;
const LIBINPUT_EVENT_GESTURE_PINCH_UPDATE: u32 = 804;
const LIBINPUT_EVENT_GESTURE_PINCH_END: u32 = 805;
const LIBINPUT_EVENT_GESTURE_HOLD_BEGIN: u32 = 806;
const LIBINPUT_EVENT_GESTURE_HOLD_END: u32 = 807;
const LIBINPUT_EVENT_SWITCH_TOGGLE: u32 = 900;

// `enum libinput_switch` / `enum libinput_switch_state`
const LIBINPUT_SWITCH_LID: u32 = 1;
const LIBINPUT_SWITCH_TABLET_MODE: u32 = 2;
const LIBINPUT_SWITCH_STATE_ON: u32 = 1;

/// Touch and tablet positions are asked for on this grid, then made
/// fractions.
const TOUCH_GRID: u32 = 1 << 16;
/// Tablets and tools the session tells apart at once.
const MAX_TABLETS: usize = 16;
const MAX_TOOLS: usize = 32;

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

// `enum libinput_device_capability`
const LIBINPUT_DEVICE_CAP_KEYBOARD: u32 = 0;
const LIBINPUT_DEVICE_CAP_TOUCH: u32 = 2;
const LIBINPUT_DEVICE_CAP_TABLET_TOOL: u32 = 3;

// `enum libinput_led`
const LIBINPUT_LED_NUM_LOCK: u32 = 1 << 0;
const LIBINPUT_LED_CAPS_LOCK: u32 = 1 << 1;
const LIBINPUT_LED_SCROLL_LOCK: u32 = 1 << 2;

/// The scroll method for a touchpad offering `available` methods: two
/// fingers when chosen and offered, otherwise edge scrolling when offered,
/// otherwise none (`LIBINPUT_CONFIG_SCROLL_NO_SCROLL`).
fn scroll_method(available: u32, two_finger: bool) -> u32 {
    if two_finger && available & LIBINPUT_CONFIG_SCROLL_2FG != 0 {
        LIBINPUT_CONFIG_SCROLL_2FG
    } else if available & LIBINPUT_CONFIG_SCROLL_EDGE != 0 {
        LIBINPUT_CONFIG_SCROLL_EDGE
    } else {
        LIBINPUT_CONFIG_SCROLL_NO_SCROLL
    }
}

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
    // Through Crystal's device broker when the session has one.
    // SAFETY: libinput passes a valid NUL-terminated device path.
    let name = unsafe { CStr::from_ptr(path) };
    let device = super::fs::path_from_bytes(name.to_bytes().to_vec());
    if let Some(opened) = crate::input::broker::open(&device) {
        return match opened {
            Ok(fd) => std::os::fd::IntoRawFd::into_raw_fd(fd),
            Err(err) => -err.raw_os_error().unwrap_or(1),
        };
    }
    // SAFETY: libinput passes a valid NUL-terminated device path.
    match unsafe { ffi::openat(ffi::AT_FDCWD, path, flags | ffi::O_CLOEXEC, 0) } {
        Ok(fd) => fd,
        Err(err) => -err.raw_os_error().unwrap_or(1),
    }
}

unsafe extern "C" fn close_restricted(fd: c_int, _user_data: *mut c_void) {
    crate::input::broker::closed(fd);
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
    event_get_gesture_event: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_gesture_get_finger_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_gesture_get_cancelled: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_gesture_get_dx: unsafe extern "C" fn(*mut c_void) -> f64,
    event_gesture_get_dy: unsafe extern "C" fn(*mut c_void) -> f64,
    event_gesture_get_scale: unsafe extern "C" fn(*mut c_void) -> f64,
    event_gesture_get_angle_delta: unsafe extern "C" fn(*mut c_void) -> f64,
    event_get_switch_event: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    event_switch_get_switch: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    event_switch_get_switch_state: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    event_get_touch_event: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_touch_get_seat_slot: unsafe extern "C" fn(*mut c_void) -> i32,
    event_touch_get_x_transformed: unsafe extern "C" fn(*mut c_void, u32) -> f64,
    event_touch_get_y_transformed: unsafe extern "C" fn(*mut c_void, u32) -> f64,
    event_get_tablet_tool_event: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_tablet_tool_get_tool: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_tablet_tool_get_x_transformed: unsafe extern "C" fn(*mut c_void, u32) -> f64,
    event_tablet_tool_get_y_transformed: unsafe extern "C" fn(*mut c_void, u32) -> f64,
    event_tablet_tool_get_pressure: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_distance: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_tilt_x: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_tilt_y: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_rotation: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_slider_position: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_wheel_delta: unsafe extern "C" fn(*mut c_void) -> f64,
    event_tablet_tool_get_wheel_delta_discrete: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_pressure_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_distance_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_tilt_x_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_tilt_y_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_rotation_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_slider_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_wheel_has_changed: unsafe extern "C" fn(*mut c_void) -> c_int,
    event_tablet_tool_get_proximity_state: unsafe extern "C" fn(*mut c_void) -> u32,
    event_tablet_tool_get_tip_state: unsafe extern "C" fn(*mut c_void) -> u32,
    event_tablet_tool_get_button: unsafe extern "C" fn(*mut c_void) -> u32,
    event_tablet_tool_get_button_state: unsafe extern "C" fn(*mut c_void) -> u32,
    tablet_tool_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    tablet_tool_unref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    tablet_tool_get_type: unsafe extern "C" fn(*mut c_void) -> u32,
    tablet_tool_get_serial: unsafe extern "C" fn(*mut c_void) -> u64,
    tablet_tool_get_tool_id: unsafe extern "C" fn(*mut c_void) -> u64,
    tablet_tool_has_pressure: unsafe extern "C" fn(*mut c_void) -> c_int,
    tablet_tool_has_distance: unsafe extern "C" fn(*mut c_void) -> c_int,
    tablet_tool_has_tilt: unsafe extern "C" fn(*mut c_void) -> c_int,
    tablet_tool_has_rotation: unsafe extern "C" fn(*mut c_void) -> c_int,
    tablet_tool_has_slider: unsafe extern "C" fn(*mut c_void) -> c_int,
    tablet_tool_has_wheel: unsafe extern "C" fn(*mut c_void) -> c_int,
    device_get_id_vendor: unsafe extern "C" fn(*mut c_void) -> u32,
    device_get_id_product: unsafe extern "C" fn(*mut c_void) -> u32,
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
                event_get_gesture_event: load_sym(libinput, c"libinput_event_get_gesture_event")?,
                event_gesture_get_finger_count: load_sym(
                    libinput,
                    c"libinput_event_gesture_get_finger_count",
                )?,
                event_gesture_get_cancelled: load_sym(
                    libinput,
                    c"libinput_event_gesture_get_cancelled",
                )?,
                event_gesture_get_dx: load_sym(libinput, c"libinput_event_gesture_get_dx")?,
                event_gesture_get_dy: load_sym(libinput, c"libinput_event_gesture_get_dy")?,
                event_gesture_get_scale: load_sym(libinput, c"libinput_event_gesture_get_scale")?,
                event_gesture_get_angle_delta: load_sym(
                    libinput,
                    c"libinput_event_gesture_get_angle_delta",
                )?,
                event_get_switch_event: load_sym(libinput, c"libinput_event_get_switch_event").ok(),
                event_switch_get_switch: load_sym(libinput, c"libinput_event_switch_get_switch")
                    .ok(),
                event_switch_get_switch_state: load_sym(
                    libinput,
                    c"libinput_event_switch_get_switch_state",
                )
                .ok(),
                event_get_touch_event: load_sym(libinput, c"libinput_event_get_touch_event")?,
                event_touch_get_seat_slot: load_sym(
                    libinput,
                    c"libinput_event_touch_get_seat_slot",
                )?,
                event_touch_get_x_transformed: load_sym(
                    libinput,
                    c"libinput_event_touch_get_x_transformed",
                )?,
                event_touch_get_y_transformed: load_sym(
                    libinput,
                    c"libinput_event_touch_get_y_transformed",
                )?,
                event_get_tablet_tool_event: load_sym(
                    libinput,
                    c"libinput_event_get_tablet_tool_event",
                )?,
                event_tablet_tool_get_tool: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_tool",
                )?,
                event_tablet_tool_get_x_transformed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_x_transformed",
                )?,
                event_tablet_tool_get_y_transformed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_y_transformed",
                )?,
                event_tablet_tool_get_pressure: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_pressure",
                )?,
                event_tablet_tool_get_distance: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_distance",
                )?,
                event_tablet_tool_get_tilt_x: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_tilt_x",
                )?,
                event_tablet_tool_get_tilt_y: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_tilt_y",
                )?,
                event_tablet_tool_get_rotation: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_rotation",
                )?,
                event_tablet_tool_get_slider_position: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_slider_position",
                )?,
                event_tablet_tool_get_wheel_delta: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_wheel_delta",
                )?,
                event_tablet_tool_get_wheel_delta_discrete: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_wheel_delta_discrete",
                )?,
                event_tablet_tool_pressure_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_pressure_has_changed",
                )?,
                event_tablet_tool_distance_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_distance_has_changed",
                )?,
                event_tablet_tool_tilt_x_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_tilt_x_has_changed",
                )?,
                event_tablet_tool_tilt_y_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_tilt_y_has_changed",
                )?,
                event_tablet_tool_rotation_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_rotation_has_changed",
                )?,
                event_tablet_tool_slider_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_slider_has_changed",
                )?,
                event_tablet_tool_wheel_has_changed: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_wheel_has_changed",
                )?,
                event_tablet_tool_get_proximity_state: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_proximity_state",
                )?,
                event_tablet_tool_get_tip_state: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_tip_state",
                )?,
                event_tablet_tool_get_button: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_button",
                )?,
                event_tablet_tool_get_button_state: load_sym(
                    libinput,
                    c"libinput_event_tablet_tool_get_button_state",
                )?,
                tablet_tool_ref: load_sym(libinput, c"libinput_tablet_tool_ref")?,
                tablet_tool_unref: load_sym(libinput, c"libinput_tablet_tool_unref")?,
                tablet_tool_get_type: load_sym(libinput, c"libinput_tablet_tool_get_type")?,
                tablet_tool_get_serial: load_sym(libinput, c"libinput_tablet_tool_get_serial")?,
                tablet_tool_get_tool_id: load_sym(libinput, c"libinput_tablet_tool_get_tool_id")?,
                tablet_tool_has_pressure: load_sym(libinput, c"libinput_tablet_tool_has_pressure")?,
                tablet_tool_has_distance: load_sym(libinput, c"libinput_tablet_tool_has_distance")?,
                tablet_tool_has_tilt: load_sym(libinput, c"libinput_tablet_tool_has_tilt")?,
                tablet_tool_has_rotation: load_sym(libinput, c"libinput_tablet_tool_has_rotation")?,
                tablet_tool_has_slider: load_sym(libinput, c"libinput_tablet_tool_has_slider")?,
                tablet_tool_has_wheel: load_sym(libinput, c"libinput_tablet_tool_has_wheel")?,
                device_get_id_vendor: load_sym(libinput, c"libinput_device_get_id_vendor")?,
                device_get_id_product: load_sym(libinput, c"libinput_device_get_id_product")?,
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
/// [`SeatEvent`]s, touchpad gestures (swipe, pinch, hold), touchscreens,
/// and drawing tablet tools included. Clickpads use software button areas (bottom-left = left click,
/// bottom-right = right click) unless clickfinger is explicitly enabled.
pub struct InputSession {
    api: &'static Api,
    udev: *mut c_void,
    ctx: *mut c_void,
    devices: Vec<*mut c_void>,
    config: InputConfig,
    leds: Option<KeyboardLeds>,
    /// Attached tablets, numbered for the session.
    tablets: Vec<(*mut c_void, u32)>,
    next_tablet: u32,
    /// Retained tools, numbered for the session (a tool without a serial
    /// is only told apart by its `libinput_tablet_tool`), and whether each
    /// is in range: one in range is never forgotten.
    tools: Vec<(*mut c_void, TabletTool, bool)>,
    next_tool: u64,
    /// Tablet arrivals and departures read while events were discarded.
    pending: Vec<SeatEvent>,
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
            tablets: Vec::new(),
            next_tablet: 0,
            tools: Vec::new(),
            next_tool: 0,
            pending: Vec::new(),
        };
        // Drain initial DEVICE_ADDED events so every device is configured
        // before the first input arrives.
        session.discard()?;
        Ok(session)
    }

    /// Number of input devices currently attached to the seat.
    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    /// Whether a touchscreen is attached.
    pub fn has_touch(&self) -> bool {
        self.devices.iter().any(|&dev| {
            // SAFETY: every pointer in `self.devices` is a live retained `libinput_device`.
            unsafe { (self.api.device_has_capability)(dev, LIBINPUT_DEVICE_CAP_TOUCH) != 0 }
        })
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
        self.discard()?;
        for &dev in &self.devices {
            self.apply_leds_device(dev);
        }
        Ok(())
    }

    /// Reads and drops queued input, keeping tablets coming and going.
    fn discard(&mut self) -> io::Result<()> {
        let mut discard = Vec::new();
        self.read(&mut discard)?;
        self.pending.extend(discard.into_iter().filter(|event| {
            matches!(
                event,
                SeatEvent::Tablet(TabletEvent::Added { .. } | TabletEvent::Removed { .. })
            )
        }));
        Ok(())
    }

    /// Dispatches pending kernel input and appends translated events to `out`.
    pub fn read(&mut self, out: &mut Vec<SeatEvent>) -> io::Result<()> {
        out.append(&mut self.pending);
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
                    self.add_tablet(dev, out);
                }
            }
            LIBINPUT_EVENT_DEVICE_REMOVED => {
                // SAFETY: `event` is a device event.
                let dev = unsafe { (self.api.event_get_device)(event) };
                if let Some(index) = self.tablets.iter().position(|&(d, _)| d == dev) {
                    let (_, device) = self.tablets.swap_remove(index);
                    out.push(SeatEvent::Tablet(TabletEvent::Removed { device }));
                }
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
                            out.push(SeatEvent::PointerAxis {
                                axis,
                                value,
                                source: ScrollSource::Wheel,
                                v120,
                            });
                        }
                    }
                }
            }
            // Two-finger or edge scrolling, whichever the device was given.
            LIBINPUT_EVENT_POINTER_SCROLL_FINGER => {
                self.push_scroll_axes(event, ScrollSource::Finger, out);
            }
            LIBINPUT_EVENT_POINTER_SCROLL_CONTINUOUS => {
                self.push_scroll_axes(event, ScrollSource::Continuous, out);
            }
            LIBINPUT_EVENT_GESTURE_SWIPE_BEGIN..=LIBINPUT_EVENT_GESTURE_HOLD_END => {
                if let Some(gesture) = self.gesture(kind, event) {
                    out.push(SeatEvent::Gesture(gesture));
                }
            }
            LIBINPUT_EVENT_TOUCH_DOWN..=LIBINPUT_EVENT_TOUCH_FRAME => {
                out.push(self.touch(kind, event));
            }
            LIBINPUT_EVENT_TABLET_TOOL_AXIS..=LIBINPUT_EVENT_TABLET_TOOL_BUTTON => {
                if let Some(tablet) = self.tablet(kind, event) {
                    out.push(SeatEvent::Tablet(tablet));
                }
            }
            LIBINPUT_EVENT_SWITCH_TOGGLE => {
                if let (Some(get_sw), Some(sw_kind), Some(sw_state)) = (
                    self.api.event_get_switch_event,
                    self.api.event_switch_get_switch,
                    self.api.event_switch_get_switch_state,
                ) {
                    // SAFETY: `event` is a switch toggle event.
                    let sw = unsafe { get_sw(event) };
                    if !sw.is_null() {
                        // SAFETY: `sw` is the switch view of the live `event`.
                        let which = unsafe { sw_kind(sw) };
                        // SAFETY: as above.
                        let on = unsafe { sw_state(sw) } == LIBINPUT_SWITCH_STATE_ON;
                        match which {
                            LIBINPUT_SWITCH_LID => out.push(SeatEvent::LidClosed(on)),
                            LIBINPUT_SWITCH_TABLET_MODE => out.push(SeatEvent::TabletMode(on)),
                            _ => {}
                        }
                    }
                }
            }
            // The deprecated legacy POINTER_AXIS and tablet pads are ignored.
            _ => {}
        }
    }

    fn add_tablet(&mut self, dev: *mut c_void, out: &mut Vec<SeatEvent>) {
        // SAFETY: `dev` is a live retained `libinput_device`.
        let tablet =
            unsafe { (self.api.device_has_capability)(dev, LIBINPUT_DEVICE_CAP_TABLET_TOOL) };
        if tablet == 0
            || self.tablets.len() >= MAX_TABLETS
            || self.tablets.iter().any(|&(d, _)| d == dev)
        {
            return;
        }
        let device = self.next_tablet;
        self.next_tablet = self.next_tablet.wrapping_add(1);
        self.tablets.push((dev, device));
        // SAFETY: as above.
        let (vendor, product) = unsafe {
            (
                (self.api.device_get_id_vendor)(dev),
                (self.api.device_get_id_product)(dev),
            )
        };
        out.push(SeatEvent::Tablet(TabletEvent::Added {
            device,
            vendor,
            product,
        }));
    }

    /// The session's description of `tool`, retained the first time, and
    /// now `in_range` or not. None when every retained tool is in range.
    fn tool(&mut self, tool: *mut c_void, in_range: bool) -> Option<TabletTool> {
        if let Some((_, known, range)) = self.tools.iter_mut().find(|(t, ..)| *t == tool) {
            *range = in_range;
            return Some(*known);
        }
        let evict = self.tools.iter().position(|&(.., range)| !range);
        if self.tools.len() >= MAX_TOOLS && evict.is_none() {
            return None;
        }
        // SAFETY: `tool` is the live tool of the current tablet event; every
        // getter is valid on it.
        unsafe {
            let kind = match (self.api.tablet_tool_get_type)(tool) {
                1 => TabletToolKind::Pen,
                2 => TabletToolKind::Eraser,
                3 => TabletToolKind::Brush,
                4 => TabletToolKind::Pencil,
                5 => TabletToolKind::Airbrush,
                6 => TabletToolKind::Mouse,
                7 => TabletToolKind::Lens,
                // Totems have no Wayland tool type.
                _ => return None,
            };
            let mut axes = 0;
            for (has, bit) in [
                (self.api.tablet_tool_has_pressure, tablet_axis::PRESSURE),
                (self.api.tablet_tool_has_distance, tablet_axis::DISTANCE),
                (self.api.tablet_tool_has_tilt, tablet_axis::TILT),
                (self.api.tablet_tool_has_rotation, tablet_axis::ROTATION),
                (self.api.tablet_tool_has_slider, tablet_axis::SLIDER),
                (self.api.tablet_tool_has_wheel, tablet_axis::WHEEL),
            ] {
                if has(tool) != 0 {
                    axes |= bit;
                }
            }
            let known = TabletTool {
                id: self.next_tool,
                kind,
                serial: (self.api.tablet_tool_get_serial)(tool),
                hardware_id: (self.api.tablet_tool_get_tool_id)(tool),
                axes,
            };
            if self.tools.len() >= MAX_TOOLS
                && let Some(evict) = evict
            {
                let (old, ..) = self.tools.remove(evict);
                (self.api.tablet_tool_unref)(old);
            }
            (self.api.tablet_tool_ref)(tool);
            self.tools.push((tool, known, in_range));
            self.next_tool += 1;
            Some(known)
        }
    }

    fn tablet(&mut self, kind: u32, event: *mut c_void) -> Option<TabletEvent> {
        // SAFETY: `event` is a live device event.
        let dev = unsafe { (self.api.event_get_device)(event) };
        let device = self.tablets.iter().find(|&&(d, _)| d == dev)?.1;
        // SAFETY: `kind` is a tablet tool type, so `event` has a tablet tool
        // view, and every getter below is valid on it for that type.
        unsafe {
            let ev = (self.api.event_get_tablet_tool_event)(event);
            if ev.is_null() {
                return None;
            }
            let in_range = kind != LIBINPUT_EVENT_TABLET_TOOL_PROXIMITY
                || (self.api.event_tablet_tool_get_proximity_state)(ev) != 0;
            let tool = self.tool((self.api.event_tablet_tool_get_tool)(ev), in_range)?;
            let api = self.api;
            let grid = f64::from(TOUCH_GRID);
            let changed = |has: unsafe extern "C" fn(*mut c_void) -> c_int, bit: u8| {
                if has(ev) != 0 { bit } else { 0 }
            };
            let axes = TabletAxes {
                x: ((api.event_tablet_tool_get_x_transformed)(ev, TOUCH_GRID) / grid)
                    .clamp(0.0, 1.0),
                y: ((api.event_tablet_tool_get_y_transformed)(ev, TOUCH_GRID) / grid)
                    .clamp(0.0, 1.0),
                pressure: (api.event_tablet_tool_get_pressure)(ev),
                distance: (api.event_tablet_tool_get_distance)(ev),
                tilt: (
                    (api.event_tablet_tool_get_tilt_x)(ev),
                    (api.event_tablet_tool_get_tilt_y)(ev),
                ),
                rotation: (api.event_tablet_tool_get_rotation)(ev),
                slider: (api.event_tablet_tool_get_slider_position)(ev),
                wheel: (
                    (api.event_tablet_tool_get_wheel_delta)(ev),
                    (api.event_tablet_tool_get_wheel_delta_discrete)(ev),
                ),
                changed: changed(
                    api.event_tablet_tool_pressure_has_changed,
                    tablet_axis::PRESSURE,
                ) | changed(
                    api.event_tablet_tool_distance_has_changed,
                    tablet_axis::DISTANCE,
                ) | changed(api.event_tablet_tool_tilt_x_has_changed, tablet_axis::TILT)
                    | changed(api.event_tablet_tool_tilt_y_has_changed, tablet_axis::TILT)
                    | changed(
                        api.event_tablet_tool_rotation_has_changed,
                        tablet_axis::ROTATION,
                    )
                    | changed(
                        api.event_tablet_tool_slider_has_changed,
                        tablet_axis::SLIDER,
                    )
                    | changed(api.event_tablet_tool_wheel_has_changed, tablet_axis::WHEEL),
            };
            Some(match kind {
                LIBINPUT_EVENT_TABLET_TOOL_AXIS => TabletEvent::Axis { device, tool, axes },
                LIBINPUT_EVENT_TABLET_TOOL_PROXIMITY => TabletEvent::Proximity {
                    device,
                    tool,
                    entered: (api.event_tablet_tool_get_proximity_state)(ev) != 0,
                    axes,
                },
                LIBINPUT_EVENT_TABLET_TOOL_TIP => TabletEvent::Tip {
                    device,
                    tool,
                    down: (api.event_tablet_tool_get_tip_state)(ev) != 0,
                    axes,
                },
                LIBINPUT_EVENT_TABLET_TOOL_BUTTON => TabletEvent::Button {
                    device,
                    tool,
                    button: (api.event_tablet_tool_get_button)(ev),
                    pressed: (api.event_tablet_tool_get_button_state)(ev) == LIBINPUT_STATE_PRESSED,
                },
                _ => return None,
            })
        }
    }

    fn gesture(&self, kind: u32, event: *mut c_void) -> Option<Gesture> {
        // SAFETY: `kind` is a gesture type, so `event` has a gesture view,
        // and every getter below is valid on it for that type.
        unsafe {
            let gesture = (self.api.event_get_gesture_event)(event);
            if gesture.is_null() {
                return None;
            }
            let fingers = || (self.api.event_gesture_get_finger_count)(gesture).max(0) as u32;
            let cancelled = || (self.api.event_gesture_get_cancelled)(gesture) != 0;
            let delta = || {
                (
                    (self.api.event_gesture_get_dx)(gesture),
                    (self.api.event_gesture_get_dy)(gesture),
                )
            };
            Some(match kind {
                LIBINPUT_EVENT_GESTURE_SWIPE_BEGIN => Gesture::SwipeBegin { fingers: fingers() },
                LIBINPUT_EVENT_GESTURE_SWIPE_UPDATE => {
                    let (dx, dy) = delta();
                    Gesture::SwipeUpdate { dx, dy }
                }
                LIBINPUT_EVENT_GESTURE_SWIPE_END => Gesture::SwipeEnd {
                    cancelled: cancelled(),
                },
                LIBINPUT_EVENT_GESTURE_PINCH_BEGIN => Gesture::PinchBegin { fingers: fingers() },
                LIBINPUT_EVENT_GESTURE_PINCH_UPDATE => {
                    let (dx, dy) = delta();
                    Gesture::PinchUpdate {
                        dx,
                        dy,
                        scale: (self.api.event_gesture_get_scale)(gesture),
                        rotation: (self.api.event_gesture_get_angle_delta)(gesture),
                    }
                }
                LIBINPUT_EVENT_GESTURE_PINCH_END => Gesture::PinchEnd {
                    cancelled: cancelled(),
                },
                LIBINPUT_EVENT_GESTURE_HOLD_BEGIN => Gesture::HoldBegin { fingers: fingers() },
                LIBINPUT_EVENT_GESTURE_HOLD_END => Gesture::HoldEnd {
                    cancelled: cancelled(),
                },
                _ => return None,
            })
        }
    }

    fn touch(&self, kind: u32, event: *mut c_void) -> SeatEvent {
        // SAFETY: `kind` is a touch type, so `event` has a touch view; slot
        // and position are only read for the types that carry them.
        unsafe {
            let touch = (self.api.event_get_touch_event)(event);
            let slot = || (self.api.event_touch_get_seat_slot)(touch);
            let position = || {
                let grid = f64::from(TOUCH_GRID);
                (
                    ((self.api.event_touch_get_x_transformed)(touch, TOUCH_GRID) / grid)
                        .clamp(0.0, 1.0),
                    ((self.api.event_touch_get_y_transformed)(touch, TOUCH_GRID) / grid)
                        .clamp(0.0, 1.0),
                )
            };
            match kind {
                _ if touch.is_null() => SeatEvent::TouchCancel,
                LIBINPUT_EVENT_TOUCH_DOWN => {
                    let (x, y) = position();
                    SeatEvent::TouchDown { slot: slot(), x, y }
                }
                LIBINPUT_EVENT_TOUCH_MOTION => {
                    let (x, y) = position();
                    SeatEvent::TouchMotion { slot: slot(), x, y }
                }
                LIBINPUT_EVENT_TOUCH_UP => SeatEvent::TouchUp { slot: slot() },
                LIBINPUT_EVENT_TOUCH_FRAME => SeatEvent::TouchFrame,
                LIBINPUT_EVENT_TOUCH_CANCEL => SeatEvent::TouchCancel,
                _ => SeatEvent::TouchCancel,
            }
        }
    }

    fn push_scroll_axes(&self, event: *mut c_void, source: ScrollSource, out: &mut Vec<SeatEvent>) {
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
                // libinput ends finger and continuous scrolling with a
                // zero value on the axis.
                out.push(if value == 0.0 {
                    SeatEvent::PointerAxisStop { axis, source }
                } else {
                    SeatEvent::PointerAxis {
                        axis,
                        value,
                        source,
                        v120: 0.0,
                    }
                });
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
            // Touchpad scroll method: two fingers when chosen. Otherwise
            // edge scrolling where the touchpad has it (one finger along the
            // edge, so multi-finger gestures stay ignored), else none.
            // Physical mouse scroll wheels are unaffected.
            let scroll_methods = (self.api.config_scroll_get_methods)(dev);
            let method = scroll_method(scroll_methods, self.config.two_finger_scroll);
            if scroll_methods != 0 {
                let _ = (self.api.config_scroll_set_method)(dev, method);
            }
            // Natural scrolling.
            if (self.api.config_scroll_has_natural_scroll)(dev) != 0 {
                let _ = (self.api.config_scroll_set_natural_scroll_enabled)(
                    dev,
                    c_int::from(self.config.natural_scroll),
                );
            }
            // Disable-while-typing has no setting: libinput's own default
            // (on for built-in touchpads) applies.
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
            for (tool, ..) in self.tools.drain(..) {
                (self.api.tablet_tool_unref)(tool);
            }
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
    #[test]
    fn edge_scrolling_stands_in_when_two_fingers_are_off() {
        let both = LIBINPUT_CONFIG_SCROLL_2FG | LIBINPUT_CONFIG_SCROLL_EDGE;
        assert_eq!(super::scroll_method(both, true), LIBINPUT_CONFIG_SCROLL_2FG);
        assert_eq!(
            super::scroll_method(both, false),
            LIBINPUT_CONFIG_SCROLL_EDGE
        );
        assert_eq!(
            super::scroll_method(LIBINPUT_CONFIG_SCROLL_2FG, false),
            LIBINPUT_CONFIG_SCROLL_NO_SCROLL
        );
        assert_eq!(
            super::scroll_method(LIBINPUT_CONFIG_SCROLL_EDGE, true),
            LIBINPUT_CONFIG_SCROLL_EDGE
        );
    }

    use super::*;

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
