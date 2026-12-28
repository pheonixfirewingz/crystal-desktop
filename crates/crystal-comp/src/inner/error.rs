//! `wl_display.error` codes: each interface's `<enum name="error">`, named
//! `INTERFACE_ENTRY`. A code means something only on an object of its
//! interface, so each is raised on one.

pub(super) const DISPLAY_INVALID_OBJECT: u32 = 0;
pub(super) const DISPLAY_INVALID_METHOD: u32 = 1;
pub(super) const DISPLAY_NO_MEMORY: u32 = 2;

pub(super) const SHM_INVALID_FORMAT: u32 = 0;
pub(super) const SHM_INVALID_STRIDE: u32 = 1;
pub(super) const SHM_INVALID_FD: u32 = 2;

pub(super) const SURFACE_INVALID_SCALE: u32 = 0;
pub(super) const SURFACE_INVALID_TRANSFORM: u32 = 1;
pub(super) const SURFACE_INVALID_OFFSET: u32 = 3;
pub(super) const SURFACE_NO_BUFFER: u32 = 5;

pub(super) const SUBCOMPOSITOR_BAD_SURFACE: u32 = 0;
pub(super) const SUBCOMPOSITOR_BAD_PARENT: u32 = 1;
pub(super) const SUBSURFACE_BAD_SURFACE: u32 = 0;

pub(super) const WM_BASE_ROLE: u32 = 0;
pub(super) const WM_BASE_INVALID_POPUP_PARENT: u32 = 3;
pub(super) const WM_BASE_INVALID_POSITIONER: u32 = 5;
pub(super) const XDG_SURFACE_ALREADY_CONSTRUCTED: u32 = 2;
pub(super) const XDG_SURFACE_INVALID_SERIAL: u32 = 4;
pub(super) const XDG_SURFACE_INVALID_SIZE: u32 = 5;
pub(super) const POSITIONER_INVALID_INPUT: u32 = 0;
pub(super) const TOPLEVEL_INVALID_PARENT: u32 = 1;
pub(super) const TOPLEVEL_INVALID_SIZE: u32 = 2;

pub(super) const VIEWPORTER_VIEWPORT_EXISTS: u32 = 0;
pub(super) const VIEWPORT_BAD_VALUE: u32 = 0;
pub(super) const VIEWPORT_BAD_SIZE: u32 = 1;
pub(super) const VIEWPORT_OUT_OF_BUFFER: u32 = 2;
pub(super) const VIEWPORT_NO_SURFACE: u32 = 3;

pub(super) const DATA_DEVICE_ROLE: u32 = 0;
pub(super) const DATA_DEVICE_USED_SOURCE: u32 = 1;
pub(super) const DATA_OFFER_INVALID_FINISH: u32 = 0;
pub(super) const DATA_OFFER_INVALID_ACTION_MASK: u32 = 1;
pub(super) const DATA_OFFER_INVALID_OFFER: u32 = 3;
pub(super) const DATA_SOURCE_INVALID_ACTION_MASK: u32 = 0;

pub(super) const POINTER_ROLE: u32 = 0;
pub(super) const FIXES_INVALID_ACK_REMOVE: u32 = 0;

pub(super) const COLOR_REPRESENTATION_SURFACE_EXISTS: u32 = 1;
pub(super) const COLOR_REPRESENTATION_ALPHA_MODE: u32 = 1;
pub(super) const COLOR_REPRESENTATION_COEFFICIENTS: u32 = 2;
pub(super) const COLOR_REPRESENTATION_INERT: u32 = 4;
pub(super) const COLOR_REPRESENTATION_CHROMA_LOCATION: u32 = 5;

pub(super) const FRACTIONAL_SCALE_EXISTS: u32 = 0;
pub(super) const CURSOR_SHAPE_INVALID_SHAPE: u32 = 1;
pub(super) const ACTIVATION_TOKEN_ALREADY_USED: u32 = 0;
pub(super) const SECURITY_CONTEXT_ALREADY_USED: u32 = 1;
pub(super) const SECURITY_CONTEXT_ALREADY_SET: u32 = 2;
pub(super) const POINTER_CONSTRAINTS_ALREADY_CONSTRAINED: u32 = 1;
pub(super) const SHORTCUTS_ALREADY_INHIBITED: u32 = 0;

pub(super) const SYNCOBJ_SURFACE_EXISTS: u32 = 0;
pub(super) const SYNCOBJ_INVALID_TIMELINE: u32 = 1;
pub(super) const SYNCOBJ_NO_SURFACE: u32 = 1;
pub(super) const SYNCOBJ_UNSUPPORTED_BUFFER: u32 = 2;
pub(super) const SYNCOBJ_NO_BUFFER: u32 = 3;
pub(super) const SYNCOBJ_NO_ACQUIRE_POINT: u32 = 4;
pub(super) const SYNCOBJ_NO_RELEASE_POINT: u32 = 5;
pub(super) const SYNCOBJ_CONFLICTING_POINTS: u32 = 6;

pub(super) const DMABUF_PARAMS_ALREADY_USED: u32 = 0;
pub(super) const DMABUF_PARAMS_PLANE_IDX: u32 = 1;
pub(super) const DMABUF_PARAMS_PLANE_SET: u32 = 2;
pub(super) const DMABUF_PARAMS_INCOMPLETE: u32 = 3;
pub(super) const DMABUF_PARAMS_INVALID_FORMAT: u32 = 4;
pub(super) const DMABUF_PARAMS_INVALID_DIMENSIONS: u32 = 5;
pub(super) const DMABUF_PARAMS_OUT_OF_BOUNDS: u32 = 6;
pub(super) const DMABUF_FEEDBACK_INVALID_DEV_T_SIZE: u32 = 8;

pub(super) const EXPORTER_INVALID_SURFACE: u32 = 0;
pub(super) const IMPORTED_INVALID_SURFACE: u32 = 0;
pub(super) const TOPLEVEL_DECORATION_ALREADY_CONSTRUCTED: u32 = 1;
pub(super) const TOPLEVEL_DECORATION_INVALID_MODE: u32 = 3;
pub(super) const TABLET_TOOL_ROLE: u32 = 0;
pub(super) const TEXT_INPUT_INVALID_ACTION: u32 = 0;

/// `in_use` has the same code in `xx_session_manager_v1`.
pub(super) const SESSION_MANAGER_IN_USE: u32 = 1;
pub(super) const SESSION_MANAGER_INVALID_REASON: u32 = 3;
// `xdg_session_v1` (these checks apply to the stable protocol only).
pub(super) const SESSION_NAME_IN_USE: u32 = 1;
pub(super) const SESSION_ALREADY_MAPPED: u32 = 2;
pub(super) const SESSION_INVALID_NAME: u32 = 3;
pub(super) const SESSION_ALREADY_ADDED: u32 = 4;

pub(super) const VIRTUAL_KEYBOARD_NO_KEYMAP: u32 = 0;
pub(super) const TOPLEVEL_DRAG_MANAGER_INVALID_SOURCE: u32 = 0;
pub(super) const TOPLEVEL_DRAG_TOPLEVEL_ATTACHED: u32 = 0;
pub(super) const TOPLEVEL_DRAG_ONGOING_DRAG: u32 = 1;
pub(super) const TOPLEVEL_ICON_INVALID_BUFFER: u32 = 1;
pub(super) const TOPLEVEL_ICON_IMMUTABLE: u32 = 2;
pub(super) const TOPLEVEL_ICON_NO_BUFFER: u32 = 3;
pub(super) const WM_DIALOG_ALREADY_USED: u32 = 0;
pub(super) const ALPHA_MODIFIER_ALREADY_CONSTRUCTED: u32 = 0;
pub(super) const ALPHA_MODIFIER_SURFACE_NO_SURFACE: u32 = 0;
pub(super) const BACKGROUND_EFFECT_EXISTS: u32 = 0;
pub(super) const BACKGROUND_EFFECT_SURFACE_DESTROYED: u32 = 0;
pub(super) const FIFO_SURFACE_DESTROYED: u32 = 0;
/// `wp_fifo_manager_v1.already_exists` and
/// `wp_commit_timing_manager_v1.commit_timer_exists`.
pub(super) const FIFO_OR_TIMER_EXISTS: u32 = 0;
pub(super) const COMMIT_TIMER_INVALID_TIMESTAMP: u32 = 0;
pub(super) const COMMIT_TIMER_TIMESTAMP_EXISTS: u32 = 1;
pub(super) const COMMIT_TIMER_SURFACE_DESTROYED: u32 = 2;
/// `wp_content_type_manager_v1.already_constructed` and
/// `wp_tearing_control_manager_v1.tearing_control_exists`.
pub(super) const PRESENTATION_HINT_EXISTS: u32 = 0;
