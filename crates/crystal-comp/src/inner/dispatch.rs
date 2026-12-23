//! Wayland client request dispatch (core, xdg-shell, extensions, and dma-buf).

use super::clipboard_send::{self, Payload};
use super::subsurface;
use super::{
    Buffer, CaptureRequest, ClientContext, ClipboardCapture, ClipboardEvent, Contact,
    DESKTOP_CLIENT, DataSourceUse, DmabufPlane, DmabufSupport, DragDescriptor, DraggedToplevel,
    GLOBAL_A11Y_CONSUMER, GLOBAL_A11Y_PROVIDER, GLOBAL_ALPHA_MODIFIER, GLOBAL_BACKGROUND_EFFECT,
    GLOBAL_COLOR_MANAGER, GLOBAL_COLOR_REPRESENTATION, GLOBAL_COMMIT_TIMING, GLOBAL_COMPOSITOR,
    GLOBAL_CONTENT_TYPE, GLOBAL_CRYSTAL_CAPTURE, GLOBAL_CRYSTAL_GLASS, GLOBAL_CRYSTAL_SHELL,
    GLOBAL_CRYSTAL_THEME, GLOBAL_CURSOR_SHAPE, GLOBAL_DATA_DEVICE_MANAGER,
    GLOBAL_DECORATION_MANAGER, GLOBAL_FIFO, GLOBAL_FIXES, GLOBAL_FOREIGN_EXPORTER_V1,
    GLOBAL_FOREIGN_EXPORTER_V2, GLOBAL_FOREIGN_IMPORTER_V1, GLOBAL_FOREIGN_IMPORTER_V2,
    GLOBAL_FRACTIONAL_SCALE, GLOBAL_IDLE_INHIBIT, GLOBAL_INPUT_METHOD, GLOBAL_INPUT_TIMESTAMPS,
    GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT, GLOBAL_LINUX_DMABUF, GLOBAL_LINUX_DRM_SYNCOBJ,
    GLOBAL_OUTPUT, GLOBAL_POINTER_CONSTRAINTS, GLOBAL_POINTER_GESTURES, GLOBAL_POINTER_WARP,
    GLOBAL_PRESENTATION, GLOBAL_PRIMARY_SELECTION, GLOBAL_RELATIVE_POINTER, GLOBAL_SEAT,
    GLOBAL_SECURITY_CONTEXT, GLOBAL_SESSION_MANAGER, GLOBAL_SHM, GLOBAL_SINGLE_PIXEL_BUFFER,
    GLOBAL_SUBCOMPOSITOR, GLOBAL_SYSTEM_BELL, GLOBAL_TABLET_MANAGER, GLOBAL_TEARING_CONTROL,
    GLOBAL_TEXT_INPUT, GLOBAL_TOPLEVEL_DRAG, GLOBAL_TOPLEVEL_ICON, GLOBAL_TOPLEVEL_TAG,
    GLOBAL_VIEWPORTER, GLOBAL_VIRTUAL_KEYBOARD, GLOBAL_WM_DIALOG, GLOBAL_XDG_ACTIVATION,
    GLOBAL_XDG_OUTPUT, GLOBAL_XDG_SESSION_MANAGER, GLOBAL_XDG_WM_BASE, GlobalOffer, InputHub,
    InputRegion, LINUX_DMABUF_VERSION, MAX_BUFFER_BYTES, MAX_DAMAGE_EXTENT, MAX_DMABUF_EXTENT,
    MAX_TOPLEVEL_ICON_BUFFER, MAX_TOPLEVEL_TAG, MoveDrag, Object, OutputState,
    PASSWORD_MANAGER_HINT, PositionerState, PrimarySourceUse, RoutedInput,
    SECRET_CLIPBOARD_LIFETIME, SecurityContext, SelectionDescriptor, SurfaceKind, SurfaceRole,
    SurfaceSnapshot, TITLEBAR_ICON_PIXELS, TOPLEVEL_ICON_PIXELS, WindowIcon, announce_globals,
    begin_resize, cancel_drag, capture_wire, close_view, color_management, configure_window,
    content_rect, ctrl_held, discard_feedback, dispatch_a11y_consumer, dispatch_a11y_provider,
    dnd_action, ensure_new_id, follow_anchors, frame_of, input_method, integer_output_scale,
    is_terminal_app_id, may_set_selection, next_serial, object_interface, open_overview,
    open_switcher, peer_view, popup_bounds, popup_focus, popup_geometry, presentation_hints,
    protocol, protocol_error, publish_cursor, queue_input, read_buffer_rows, read_new_id,
    retire_dmabuf, run_security_context_listener, send_output, send_xdg_output, set_keyboard_focus,
    set_keyboard_grab, spawn_clipboard_capture, sync_surfaces_into_wm,
    sync_wm_to_surfaces_and_configure, truncate_utf8, union_damage, unpack_size,
    update_pointer_focus, with_a11y, xdg_role_surface,
};
use crate::a11y;
use crate::desktop::ClientBuffer;
use crate::sync::Locked;
use crate::wm::{self, LayoutMode, ResizeEdges, SnapTarget};
use crystal_renderer::icon::CursorShape;
use crystal_renderer::{GlassRegion, Rect};
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    match objects.get(&message.sender_id) {
        Some(Object::A11yProvider) => {
            return dispatch_a11y_provider(connection, objects, message, context);
        }
        Some(Object::A11yConsumer) => {
            return dispatch_a11y_consumer(connection, &message, context);
        }
        _ => {}
    }
    let mut prepared_popup = if message.opcode == 2
        && matches!(
            objects.get(&message.sender_id),
            Some(Object::XdgSurface { .. })
        ) {
        let mut reader = Reader::new(&message.body);
        let id = reader.uint()?;
        let parent = reader.uint()?;
        let positioner_id = reader.uint()?;
        ensure_new_id(objects, id)?;
        let positioner = match objects.get(&positioner_id) {
            Some(Object::XdgPositioner(positioner))
                if positioner.size.is_some() && positioner.anchor_rect.is_some() =>
            {
                positioner.clone()
            }
            Some(Object::XdgPositioner(_)) => {
                return Err(protocol_error("incomplete xdg_positioner"));
            }
            _ => return Err(protocol_error("popup positioner is invalid")),
        };
        if parent != 0 && !matches!(objects.get(&parent), Some(Object::XdgSurface { .. })) {
            return Err(protocol_error("popup parent is not an xdg_surface"));
        }
        let bounds = popup_bounds(objects, context, (parent != 0).then_some(parent));
        let geometry = popup_geometry(&positioner, bounds);
        Some((id, parent, positioner, geometry))
    } else {
        None
    };
    let mut prepared_reposition = if message.opcode == 2
        && matches!(
            objects.get(&message.sender_id),
            Some(Object::XdgPopup { .. })
        ) {
        let mut reader = Reader::new(&message.body);
        let positioner_id = reader.uint()?;
        let token = reader.uint()?;
        let positioner = match objects.get(&positioner_id) {
            Some(Object::XdgPositioner(value))
                if value.size.is_some() && value.anchor_rect.is_some() =>
            {
                value.clone()
            }
            _ => return Err(protocol_error("popup repositioner is invalid")),
        };
        let parent = match objects.get(&message.sender_id) {
            Some(Object::XdgPopup { parent, .. }) => *parent,
            _ => None,
        };
        let geometry = popup_geometry(&positioner, popup_bounds(objects, context, parent));
        Some((positioner, token, geometry))
    } else {
        None
    };
    let sender_id = message.sender_id;
    let object = objects
        .get_mut(&sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::Display => match message.opcode {
            0 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::Callback);
                connection.register_interface(id, "wl_callback");
                connection.send(id, 0, Arguments::new().uint(1))?;
                connection.send(1, 1, Arguments::new().uint(id))?;
                objects.remove(&id);
                connection.unregister_interface(id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::Registry);
                connection.register_interface(id, "wl_registry");
                let (dmabuf, syncobj) = {
                    let guard = context.gpu.dmabuf.locked();
                    (
                        guard.is_some(),
                        guard.as_ref().is_some_and(|s| s.syncobj.is_some()),
                    )
                };
                let sandboxed = context.security_context.is_some();
                announce_globals(
                    connection,
                    id,
                    GlobalOffer {
                        trusted_shell: context.trusted_shell && !sandboxed,
                        a11y_consumer: context.a11y.kind.is_some() && !sandboxed,
                        capture: context.capture_client && !sandboxed,
                        ime: input_method::is_ime_client(context.client_id) && !sandboxed,
                        dmabuf,
                        syncobj,
                        sandboxed,
                    },
                )?;
            }
            _ => return Err(protocol_error("invalid wl_display opcode")),
        },
        Object::Registry => {
            if message.opcode != 0 {
                return Err(protocol_error("invalid wl_registry opcode"));
            }
            let mut reader = Reader::new(&message.body);
            let name = reader.uint()?;
            let interface = reader.string()?.to_owned();
            let version = reader.uint()?;
            let id = reader.uint()?;
            ensure_new_id(objects, id)?;
            let bound = match (name, interface.as_str()) {
                (GLOBAL_COMPOSITOR, "wl_compositor") if (1..=7).contains(&version) => {
                    Object::Compositor { version }
                }
                (GLOBAL_SHM, "wl_shm") if (1..=3).contains(&version) => {
                    connection.register_fd_event(id, 0, 1);
                    Object::Shm { version }
                }
                (GLOBAL_XDG_WM_BASE, "xdg_wm_base") if (1..=7).contains(&version) => {
                    Object::XdgWmBase { version }
                }
                (GLOBAL_SEAT, "wl_seat") if (1..=11).contains(&version) => Object::Seat { version },
                (GLOBAL_OUTPUT, "wl_output") if (1..=4).contains(&version) => {
                    Object::Output { version }
                }
                (GLOBAL_SUBCOMPOSITOR, "wl_subcompositor") if version == 1 => Object::Subcompositor,
                (GLOBAL_DECORATION_MANAGER, "zxdg_decoration_manager_v1")
                    if (1..=2).contains(&version) =>
                {
                    Object::DecorationManager
                }
                (GLOBAL_VIEWPORTER, "wp_viewporter") if version == 1 => Object::Viewporter,
                (GLOBAL_PRESENTATION, "wp_presentation") if (1..=3).contains(&version) => {
                    // Feedback flags newer than every bound version stay out.
                    context.presentation_version = context.presentation_version.max(version);
                    Object::Presentation
                }
                (GLOBAL_FIXES, "wl_fixes") if (1..=2).contains(&version) => Object::Fixes,
                (GLOBAL_POINTER_WARP, "wp_pointer_warp_v1") if version == 1 => Object::PointerWarp,
                (GLOBAL_FIFO, "wp_fifo_manager_v1") if version == 1 => Object::FifoManager,
                (GLOBAL_FOREIGN_EXPORTER_V1, "zxdg_exporter_v1") if version == 1 => {
                    Object::ForeignExporter { v2: false }
                }
                (GLOBAL_FOREIGN_IMPORTER_V1, "zxdg_importer_v1") if version == 1 => {
                    Object::ForeignImporter { v2: false }
                }
                (GLOBAL_FOREIGN_EXPORTER_V2, "zxdg_exporter_v2") if version == 1 => {
                    Object::ForeignExporter { v2: true }
                }
                (GLOBAL_FOREIGN_IMPORTER_V2, "zxdg_importer_v2") if version == 1 => {
                    Object::ForeignImporter { v2: true }
                }
                (GLOBAL_COMMIT_TIMING, "wp_commit_timing_manager_v1") if version == 1 => {
                    Object::CommitTimingManager
                }
                (GLOBAL_XDG_OUTPUT, "zxdg_output_manager_v1") if (1..=3).contains(&version) => {
                    Object::XdgOutputManager { version }
                }
                (GLOBAL_WM_DIALOG, "xdg_wm_dialog_v1") if version == 1 => Object::WmDialog,
                (GLOBAL_CONTENT_TYPE, "wp_content_type_manager_v1") if version == 1 => {
                    Object::ContentTypeManager
                }
                (GLOBAL_TEARING_CONTROL, "wp_tearing_control_manager_v1") if version == 1 => {
                    Object::TearingControlManager
                }
                (GLOBAL_ALPHA_MODIFIER, "wp_alpha_modifier_v1") if version == 1 => {
                    Object::AlphaModifier
                }
                (GLOBAL_TOPLEVEL_TAG, "xdg_toplevel_tag_manager_v1") if version == 1 => {
                    Object::ToplevelTagManager
                }
                (GLOBAL_SYSTEM_BELL, "xdg_system_bell_v1") if version == 1 => Object::SystemBell,
                (GLOBAL_SESSION_MANAGER, "xx_session_manager_v1") if version == 1 => {
                    Object::SessionManager { stable: false }
                }
                (GLOBAL_TABLET_MANAGER, "zwp_tablet_manager_v2")
                    if (1..=super::tablet::VERSION).contains(&version) =>
                {
                    Object::TabletManager
                }
                (GLOBAL_POINTER_GESTURES, "zwp_pointer_gestures_v1")
                    if (1..=3).contains(&version) =>
                {
                    Object::PointerGestures { version }
                }
                (GLOBAL_COLOR_REPRESENTATION, "wp_color_representation_manager_v1")
                    if version == 1 =>
                {
                    Object::ColorRepresentationManager
                }
                (GLOBAL_BACKGROUND_EFFECT, "ext_background_effect_manager_v1") if version == 1 => {
                    Object::BackgroundEffectManager
                }
                (GLOBAL_INPUT_TIMESTAMPS, "zwp_input_timestamps_manager_v1") if version == 1 => {
                    Object::InputTimestampsManager
                }
                (GLOBAL_XDG_SESSION_MANAGER, "xdg_session_manager_v1") if version == 1 => {
                    Object::SessionManager { stable: true }
                }
                (GLOBAL_TOPLEVEL_ICON, "xdg_toplevel_icon_manager_v1") if version == 1 => {
                    Object::ToplevelIconManager
                }
                (GLOBAL_TOPLEVEL_DRAG, "xdg_toplevel_drag_manager_v1") if version == 1 => {
                    Object::ToplevelDragManager
                }
                (GLOBAL_FRACTIONAL_SCALE, "wp_fractional_scale_manager_v1") if version == 1 => {
                    Object::FractionalScaleManager
                }
                (GLOBAL_COLOR_MANAGER, "wp_color_manager_v1")
                    if (1..=color_management::MANAGER_VERSION).contains(&version) =>
                {
                    Object::ColorManager { version }
                }
                (GLOBAL_SINGLE_PIXEL_BUFFER, "wp_single_pixel_buffer_manager_v1")
                    if version == 1 =>
                {
                    Object::SinglePixelBufferManager
                }
                (GLOBAL_CURSOR_SHAPE, "wp_cursor_shape_manager_v1")
                    if (1..=2).contains(&version) =>
                {
                    Object::CursorShapeManager { version }
                }
                (GLOBAL_XDG_ACTIVATION, "xdg_activation_v1") if version == 1 => {
                    Object::XdgActivation
                }
                (GLOBAL_PRIMARY_SELECTION, "zwp_primary_selection_device_manager_v1")
                    if version == 1 =>
                {
                    Object::PrimarySelectionManager
                }
                (GLOBAL_TEXT_INPUT, "zwp_text_input_manager_v3")
                    if (1..=input_method::TEXT_INPUT_VERSION).contains(&version) =>
                {
                    Object::TextInputManager { version }
                }
                (GLOBAL_INPUT_METHOD, "zwp_input_method_manager_v2")
                    if input_method::is_ime_client(context.client_id)
                        && context.security_context.is_none()
                        && version == input_method::INPUT_METHOD_VERSION =>
                {
                    Object::InputMethodManager
                }
                (GLOBAL_VIRTUAL_KEYBOARD, "zwp_virtual_keyboard_manager_v1")
                    if input_method::is_ime_client(context.client_id)
                        && context.security_context.is_none()
                        && version == input_method::VIRTUAL_KEYBOARD_VERSION =>
                {
                    Object::VirtualKeyboardManager
                }
                (GLOBAL_IDLE_INHIBIT, "zwp_idle_inhibit_manager_v1") if version == 1 => {
                    Object::IdleInhibitManager
                }
                (GLOBAL_RELATIVE_POINTER, "zwp_relative_pointer_manager_v1") if version == 1 => {
                    Object::RelativePointerManager
                }
                (GLOBAL_POINTER_CONSTRAINTS, "zwp_pointer_constraints_v1") if version == 1 => {
                    Object::PointerConstraints
                }
                (
                    GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT,
                    "zwp_keyboard_shortcuts_inhibit_manager_v1",
                ) if version == 1 => Object::KeyboardShortcutsInhibitManager,
                (GLOBAL_LINUX_DRM_SYNCOBJ, "wp_linux_drm_syncobj_manager_v1")
                    if version == 1
                        && context
                            .gpu
                            .dmabuf
                            .locked()
                            .as_ref()
                            .is_some_and(|s| s.syncobj.is_some()) =>
                {
                    connection.register_fd_event(id, 2, 1);
                    Object::LinuxDrmSyncobjManager
                }
                (GLOBAL_DATA_DEVICE_MANAGER, "wl_data_device_manager")
                    if (1..=4).contains(&version) =>
                {
                    Object::DataDeviceManager { version }
                }
                (GLOBAL_CRYSTAL_SHELL, "crystal_shell_v1")
                    if context.trusted_shell
                        && context.security_context.is_none()
                        && version == protocol::CRYSTAL_SHELL_VERSION =>
                {
                    Object::CrystalShell {
                        last_state: None,
                        clipboard_generation: 0,
                        wallpaper_luma_generation: 0,
                    }
                }
                (GLOBAL_SECURITY_CONTEXT, "wp_security_context_manager_v1")
                    if context.security_context.is_none() && version == 1 =>
                {
                    connection.register_fd_event(id, 1, 2);
                    Object::SecurityContextManager
                }
                (GLOBAL_CRYSTAL_THEME, "crystal_theme_v1")
                    if (1..=protocol::CRYSTAL_THEME_VERSION).contains(&version) =>
                {
                    Object::CrystalTheme {
                        version,
                        last_state: None,
                        last_surfaces: HashMap::new(),
                        last_layout: None,
                    }
                }
                (GLOBAL_CRYSTAL_GLASS, "crystal_glass_v1")
                    if version == protocol::CRYSTAL_GLASS_VERSION =>
                {
                    Object::CrystalGlass
                }
                (GLOBAL_CRYSTAL_CAPTURE, "crystal_capture_v1")
                    if context.capture_client
                        && context.security_context.is_none()
                        && version == capture_wire::VERSION =>
                {
                    connection.register_fd_event(id, capture_wire::REQ_CAPTURE, 1);
                    Object::CrystalCapture
                }
                (GLOBAL_A11Y_PROVIDER, "crystal_a11y_provider_v1")
                    if version == a11y::wire::PROVIDER_VERSION
                        && !objects
                            .values()
                            .any(|object| matches!(object, Object::A11yProvider)) =>
                {
                    connection.register_fd_event(id, a11y::wire::PROVIDER_REQ_SNAPSHOT, 1);
                    with_a11y(context, super::a11y::A11yHub::provider_bound);
                    Object::A11yProvider
                }
                (GLOBAL_A11Y_CONSUMER, "crystal_a11y_consumer_v1")
                    if context.a11y.kind.is_some()
                        && version == a11y::wire::CONSUMER_VERSION
                        && !objects
                            .values()
                            .any(|object| matches!(object, Object::A11yConsumer)) =>
                {
                    Object::A11yConsumer
                }
                (GLOBAL_LINUX_DMABUF, "zwp_linux_dmabuf_v1")
                    if (3..=LINUX_DMABUF_VERSION).contains(&version)
                        && context.gpu.dmabuf.locked().is_some() =>
                {
                    Object::LinuxDmabuf { version }
                }
                _ => return Err(protocol_error("invalid registry bind")),
            };
            objects.insert(id, bound);
            if let Some(object) = objects.get(&id) {
                connection.register_interface(id, object_interface(object));
            }
            match objects.get(&id) {
                // The two formats every compositor must support; clients
                // such as Mesa's software GL check for them.
                Some(Object::Shm { .. }) => {
                    connection.send(id, 0, Arguments::new().uint(0))?;
                    connection.send(id, 0, Arguments::new().uint(1))?;
                }
                Some(Object::Seat { .. }) => {
                    let capabilities = seat_capabilities(context);
                    connection.send(id, 0, Arguments::new().uint(capabilities))?;
                    // `name` arrived in version 2.
                    if version >= 2 {
                        connection.send(id, 1, Arguments::new().string("seat0"))?;
                    }
                }
                Some(&Object::Output { version }) => {
                    send_output(
                        connection,
                        objects,
                        id,
                        OutputState {
                            logical_size: context.output_size.load(Ordering::Acquire),
                            physical_size: context.physical_output_size.load(Ordering::Acquire),
                            scale_120: context.output_scale_120.load(Ordering::Acquire),
                            refresh_mhz: context.gpu.refresh.load(Ordering::Acquire),
                        },
                        version,
                    )?;
                    // Surfaces already shown are on this output too.
                    let mut shown: Vec<u32> = context.on_output.iter().copied().collect();
                    shown.sort_unstable();
                    for surface in shown {
                        connection.send(surface, 0, Arguments::new().object(id))?;
                    }
                }
                Some(&Object::ColorManager { version }) => {
                    color_management::send_capabilities(connection, id, version, context)?;
                }
                // Crystal blends premultiplied RGB: that is all it takes.
                Some(Object::ColorRepresentationManager) => {
                    connection.send(id, 0, Arguments::new().uint(0))?;
                    connection.send(id, 1, Arguments::new().uint(1).uint(1))?;
                    connection.send(id, 2, Arguments::new())?;
                }
                // Blur: Crystal's glass.
                Some(Object::BackgroundEffectManager) => {
                    connection.send(id, 0, Arguments::new().uint(1))?;
                }
                Some(Object::Presentation) => {
                    connection.send(
                        id,
                        0,
                        Arguments::new().uint(crystal_sys::time::MONOTONIC_CLOCK_ID),
                    )?;
                }
                // Title bars show icons at 16px and the taskbar at 24px;
                // 48px serves both, and scale 2.
                Some(Object::ToplevelIconManager) => {
                    connection.send(id, 0, Arguments::new().int(TOPLEVEL_ICON_PIXELS as i32))?;
                    connection.send(id, 1, Arguments::new())?;
                }
                Some(Object::LinuxDmabuf { version: 3 }) => {
                    let support = context.gpu.dmabuf.locked().clone();
                    for (format, modifier) in support.iter().flat_map(|s| s.formats.iter()) {
                        connection.send(
                            id,
                            1,
                            Arguments::new()
                                .uint(*format)
                                .uint((modifier >> 32) as u32)
                                .uint(*modifier as u32),
                        )?;
                    }
                }
                _ => {}
            }
        }
        // Handled before the object was looked up mutably.
        Object::A11yProvider | Object::A11yConsumer => {
            return Err(protocol_error("unexpected a11y dispatch"));
        }
        Object::Compositor { version } => match message.opcode {
            0 => {
                let comp_version = *version;
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::Surface {
                        attached: None,
                        role: None,
                        frame_callbacks: Vec::new(),
                        glass_regions: Vec::new(),
                        glass_dirty: false,
                        buffer_scale: 1,
                        pending_buffer_scale: 1,
                        damage: None,
                        surface_damage: None,
                    },
                );
                connection.register_interface(id, "wl_surface");
                if comp_version >= 6 {
                    // preferred_buffer_scale (op 2, int) + preferred_buffer_transform (op 3, uint)
                    let int_scale =
                        integer_output_scale(context.output_scale_120.load(Ordering::Acquire));
                    connection.send(id, 2, Arguments::new().int(int_scale))?;
                    connection.send(id, 3, Arguments::new().uint(0))?;
                }
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_region");
                objects.insert(
                    id,
                    Object::Region {
                        rectangles: Vec::new(),
                    },
                );
            }
            // `release` (version 7).
            2 if *version >= 7 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid wl_compositor opcode")),
        },
        Object::Shm { version } => match (message.opcode, *version) {
            (0, _) => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let size = reader.int()?;
                ensure_new_id(objects, id)?;
                if size <= 0 || size as usize > MAX_BUFFER_BYTES {
                    return Err(protocol_error("invalid SHM pool size"));
                }
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("SHM pool missing fd"))?;
                connection.register_interface(id, "wl_shm_pool");
                objects.insert(
                    id,
                    Object::Pool {
                        file: File::from(fd),
                        size: size as usize,
                    },
                );
            }
            (1, version) if version >= 2 => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid wl_shm opcode")),
        },
        Object::Pool { file, size } => match message.opcode {
            0 => {
                let pool_file = file.try_clone()?;
                let pool_size = *size;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let offset = reader.int()?;
                let width = reader.int()?;
                let height = reader.int()?;
                let stride = reader.int()?;
                let format = reader.uint()?;
                ensure_new_id(objects, id)?;
                // 64-bit: `width * 4` must not wrap to pass a short stride.
                if offset < 0
                    || width <= 0
                    || height <= 0
                    || i64::from(stride) < i64::from(width) * 4
                    || format > 1
                {
                    return Err(protocol_error("invalid SHM buffer geometry"));
                }
                let bytes = (height as usize)
                    .checked_mul(stride as usize)
                    .and_then(|n| n.checked_add(offset as usize))
                    .ok_or_else(|| protocol_error("SHM bounds overflow"))?;
                if bytes > pool_size || bytes > MAX_BUFFER_BYTES {
                    return Err(protocol_error("SHM buffer outside pool"));
                }
                connection.register_interface(id, "wl_buffer");
                objects.insert(
                    id,
                    Object::Buffer(Buffer {
                        file: pool_file,
                        offset: offset as usize,
                        width: width as u32,
                        height: height as u32,
                        stride: stride as usize,
                        size: bytes - offset as usize,
                        argb: format == 0,
                    }),
                );
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            2 => {
                // Pools only grow. Buffers read the pool with positioned I/O,
                // so existing buffers stay valid and new ones may use the
                // larger bound.
                let new_size = Reader::new(&message.body).int()?;
                if new_size < 0 || (new_size as usize) < *size {
                    return Err(protocol_error("SHM pool can only grow"));
                }
                if new_size as usize > MAX_BUFFER_BYTES {
                    return Err(protocol_error("invalid SHM pool size"));
                }
                *size = new_size as usize;
            }
            _ => return Err(protocol_error("invalid wl_shm_pool opcode")),
        },
        Object::Surface {
            attached,
            frame_callbacks,
            pending_buffer_scale,
            damage,
            surface_damage,
            ..
        } => match message.opcode {
            0 => {
                let id = message.sender_id;
                objects.remove(&id);
                context.toplevel_icons.remove(&id);
                context.surface_colors.remove(&id);
                context.pending_surface_colors.remove(&id);
                context.surface_alpha.remove(&id);
                context.pending_alpha.remove(&id);
                context.hints.surface_gone(id);
                if let Some(modifier) = context.alpha_modifiers.remove(&id)
                    && let Some(Object::AlphaModifierSurface { surface }) =
                        objects.get_mut(&modifier)
                {
                    *surface = None;
                }
                context.pending_input_regions.remove(&id);
                context.input_regions.remove(&id);
                // Its content updates can no longer be shown.
                let mut discarded = context.feedback_requests.remove(&id).unwrap_or_default();
                context.feedback_queue.retain(|&(feedback, surface, _)| {
                    if surface == id {
                        discarded.push(feedback);
                    }
                    surface != id
                });
                for feedback in discarded {
                    discard_feedback(connection, objects, feedback)?;
                }
                {
                    let output = unpack_size(context.output_size.load(Ordering::Acquire));
                    let now = Instant::now();
                    let mut surfaces = context.shared.locked();
                    let mut hub = context.input.locked();
                    surfaces.retain(|s| !(s.client_id == context.client_id && s.surface_id == id));
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    if hub
                        .wm
                        .remove_window((context.client_id, id), output, reserved, now)
                    {
                        if hub.keyboard_focus == Some((context.client_id, id)) {
                            let next = hub.wm.focused();
                            set_keyboard_focus(&mut hub, next);
                        }
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                    hub.idle_inhibitors
                        .retain(|&(c, _, s)| !(c == context.client_id && s == id));
                    hub.shortcut_inhibitors.remove(&(context.client_id, id));
                    hub.attention.remove(&(context.client_id, id));
                    if hub.pointer_focus == Some((context.client_id, id)) {
                        hub.pointer_focus = None;
                    }
                    if hub.pointer_lock == Some((context.client_id, id)) {
                        hub.pointer_lock = None;
                    }
                    if hub.keyboard_focus == Some((context.client_id, id)) {
                        let next = hub.wm.focused();
                        set_keyboard_focus(&mut hub, next);
                    }
                }
                if context.pointer_surface == Some(id) {
                    context.pointer_surface = None;
                }
                context.pending_offsets.remove(&id);
                context.pending_transforms.remove(&id);
                context.buffer_transforms.remove(&id);
                super::fifo::surface_gone(connection, objects, context, id)?;
                super::foreign::surface_gone(context, id);
                for object in objects.values_mut() {
                    if let Object::BackgroundEffect { surface }
                    | Object::ColorRepresentation { surface } = object
                        && *surface == Some(id)
                    {
                        *surface = None;
                    }
                }
                if let Some(callbacks) = context.pending_release_callbacks.remove(&id) {
                    super::commit::fire_release_callbacks(connection, objects, callbacks)?;
                }
                subsurface::drop_cached(connection, objects, context, id)?;
                subsurface::unstack(context, id, true);
                context.on_output.remove(&id);
                context.output_changes.retain(|&(surface, _)| surface != id);
                if context.cursor_images.remove(&id).is_some() {
                    let mut hub = context.input.locked();
                    if hub
                        .cursor_surface
                        .is_some_and(|(c, s, _)| c == context.client_id && s == id)
                    {
                        hub.cursor_surface = None;
                        hub.client_cursor = None;
                    }
                }
                // The id may be reused: nothing more may name it.
                with_a11y(context, |a11y, client| a11y.window_gone(client, id, false));
                context.a11y.changed.remove(&id);
                retire_dmabuf(context, id, None);
                let mut clipboard = context.clipboard.locked();
                if clipboard.drag.as_ref().is_some_and(|drag| {
                    drag.origin_client == context.client_id && drag.origin_surface == id
                }) {
                    cancel_drag(&mut clipboard);
                } else if let Some(drag) = clipboard.drag.as_mut()
                    && drag.origin_client == context.client_id
                    && drag.icon_surface == Some(id)
                {
                    drag.icon_surface = None;
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let buffer = reader.uint()?;
                let offset = (reader.int()?, reader.int()?);
                *attached = Some((buffer != 0).then_some(buffer));
                if offset != (0, 0) {
                    add_pending_offset(context, message.sender_id, offset);
                }
            }
            2 | 9 => {
                let mut reader = Reader::new(&message.body);
                let (x, y) = (reader.int()?, reader.int()?);
                let (width, height) = (reader.int()?, reader.int()?);
                // Clamp absurd values (clients pass i32::MAX for "everything").
                let x0 = x.clamp(0, MAX_DAMAGE_EXTENT);
                let y0 = y.clamp(0, MAX_DAMAGE_EXTENT);
                let x1 = x.saturating_add(width).clamp(0, MAX_DAMAGE_EXTENT);
                let y1 = y.saturating_add(height).clamp(0, MAX_DAMAGE_EXTENT);
                if x1 > x0 && y1 > y0 {
                    let rect = Rect {
                        x: x0,
                        y: y0,
                        width: (x1 - x0) as u32,
                        height: (y1 - y0) as u32,
                    };
                    let target = if message.opcode == 2 {
                        surface_damage
                    } else {
                        damage
                    };
                    *target = Some(target.map_or(rect, |old| union_damage(old, rect)));
                }
            }
            3 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                if id == 0 {
                    return Err(protocol_error("invalid new object id"));
                }
                frame_callbacks.push(id);
                ensure_new_id(objects, id)?;
                connection.register_interface(id, "wl_callback");
                objects.insert(id, Object::Callback);
            }
            4 | 5 => {
                let region = Reader::new(&message.body).uint()?;
                let rectangles = match objects.get(&region) {
                    _ if region == 0 => None,
                    Some(Object::Region { rectangles }) => Some(InputRegion::from(&rectangles[..])),
                    _ => return Err(protocol_error("surface region is not a wl_region")),
                };
                if message.opcode == 5 {
                    context
                        .pending_input_regions
                        .insert(message.sender_id, rectangles);
                }
            }
            8 => {
                let scale = Reader::new(&message.body).int()?;
                if scale < 1 {
                    return Err(protocol_error("invalid buffer scale"));
                }
                *pending_buffer_scale = scale as u32;
            }
            7 => {
                let transform = Reader::new(&message.body).int()?;
                if !(0..=7).contains(&transform) {
                    return Err(protocol_error("invalid buffer transform"));
                }
                context
                    .pending_transforms
                    .insert(message.sender_id, transform as u32);
            }
            10 => {
                let mut reader = Reader::new(&message.body);
                let offset = (reader.int()?, reader.int()?);
                add_pending_offset(context, message.sender_id, offset);
            }
            // `get_release` (version 7): a callback for when the buffer of
            // the next commit is no longer used.
            11 => {
                let id = Reader::new(&message.body).uint()?;
                ensure_new_id(objects, id)?;
                connection.register_interface(id, "wl_callback");
                objects.insert(id, Object::Callback);
                context
                    .pending_release_callbacks
                    .entry(message.sender_id)
                    .or_default()
                    .push(id);
            }
            6 => {
                let peers_before = peer_view(context, message.sender_id);
                subsurface::surface_commit(connection, objects, message.sender_id, context)?;
                if peer_view(context, message.sender_id) != peers_before {
                    context.wake_peers = true;
                }
            }
            _ => return Err(protocol_error("invalid wl_surface opcode")),
        },
        Object::Buffer(_) | Object::SinglePixelBuffer { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("invalid wl_buffer opcode"));
            }
        }
        Object::Callback => return Err(protocol_error("callback accepts no requests")),
        Object::Region { rectangles } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 | 2 => {
                let mut reader = Reader::new(&message.body);
                let x = reader.int()?;
                let y = reader.int()?;
                let width = reader.int()?;
                let height = reader.int()?;
                // Empty rectangles change nothing (Chromium sends them).
                if width <= 0 || height <= 0 {
                    return Ok(());
                }
                let rectangle = (x, y, width as u32, height as u32);
                if message.opcode == 1 {
                    rectangles.push(rectangle);
                } else {
                    *rectangles = subtract_rectangle(rectangles, rectangle);
                }
                if rectangles.len() > MAX_REGION_RECTANGLES {
                    // Too detailed to keep: the bounding box stands in (a
                    // larger input region only catches more clicks).
                    *rectangles = vec![bounding_box(rectangles)];
                }
            }
            _ => return Err(protocol_error("invalid wl_region opcode")),
        },
        Object::XdgWmBase { version } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "xdg_positioner");
                objects.insert(id, Object::XdgPositioner(PositionerState::default()));
            }
            2 => {
                let wm_version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("xdg role target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Xdg(id));
                connection.register_interface(id, "xdg_surface");
                objects.insert(
                    id,
                    Object::XdgSurface {
                        surface,
                        version: wm_version,
                        configure_serial: None,
                        acked: false,
                        toplevel: None,
                        popup: None,
                    },
                );
            }
            3 => {}
            _ => return Err(protocol_error("unsupported xdg_wm_base request")),
        },
        Object::XdgSurface {
            surface: _,
            version,
            configure_serial,
            acked,
            toplevel,
            popup,
        } => match message.opcode {
            0 => {
                let xdg = message.sender_id;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&xdg);
                context.window_geometry.remove(&xdg);
                context.initial_configures.remove(&xdg);
                if let Some(surface) = surface {
                    // The wl_surface may get a new role later.
                    if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface)
                        && *role == Some(SurfaceRole::Xdg(xdg))
                    {
                        *role = None;
                    }
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                if id == 0 {
                    return Err(protocol_error("invalid new object id"));
                }
                if toplevel.is_some() {
                    return Err(protocol_error("xdg_surface already has a role"));
                }
                if popup.is_some() {
                    return Err(protocol_error("xdg_surface already has a role"));
                }
                *toplevel = Some(id);
                let surface_version = *version;
                let xdg_surface = message.sender_id;
                let configured = context.serial;
                context.serial = context.serial.wrapping_add(1).max(1);
                *configure_serial = Some(configured);
                *acked = false;
                ensure_new_id(objects, id)?;
                connection.register_interface(id, "xdg_toplevel");
                objects.insert(
                    id,
                    Object::XdgToplevel {
                        xdg_surface,
                        version: surface_version,
                        title: String::new(),
                        app_id: String::new(),
                        maximized: false,
                        fullscreen: false,
                        parent: None,
                        foreign_parent: None,
                        dialog: false,
                        modal: false,
                        icon: None,
                        tag: String::new(),
                        min_size: (0, 0),
                        max_size: (0, 0),
                    },
                );
                // xdg-shell: the first configure answers the client's
                // initial commit (some clients are not ready before it).
                context
                    .initial_configures
                    .insert(xdg_surface, (id, configured));
                if surface_version >= 5 {
                    // window_menu, maximize, fullscreen, minimize; a phone
                    // has no window menu and no maximize.
                    let capabilities: &[u32] = if context.input.locked().wm.is_phone() {
                        &[3, 4]
                    } else {
                        &[1, 2, 3, 4]
                    };
                    let bytes: Vec<u8> = capabilities
                        .iter()
                        .flat_map(|capability| capability.to_ne_bytes())
                        .collect();
                    connection.send(id, 3, Arguments::new().array(&bytes))?;
                }
            }
            2 => {
                let (id, parent, positioner, geometry) = prepared_popup
                    .take()
                    .ok_or_else(|| protocol_error("invalid popup request"))?;
                if toplevel.is_some() || popup.is_some() {
                    return Err(protocol_error("xdg_surface already has a role"));
                }
                *popup = Some(id);
                let xdg_surface = message.sender_id;
                let (x, y, width, height) = geometry;
                let configured = context.serial;
                context.serial = context.serial.wrapping_add(1).max(1);
                *configure_serial = Some(configured);
                *acked = false;
                connection.register_interface(id, "xdg_popup");
                objects.insert(
                    id,
                    Object::XdgPopup {
                        xdg_surface,
                        parent: (parent != 0).then_some(parent),
                        positioner,
                        geometry,
                    },
                );
                connection.send(id, 0, Arguments::new().int(x).int(y).int(width).int(height))?;
                connection.send(xdg_surface, 0, Arguments::new().uint(configured))?;
            }
            3 => {
                // The visible window inside the buffer; client-drawn
                // shadows outside it are cropped (server-side frames).
                let mut reader = Reader::new(&message.body);
                let (x, y) = (reader.int()?, reader.int()?);
                let (width, height) = (reader.int()?, reader.int()?);
                if width <= 0 || height <= 0 {
                    return Err(protocol_error("invalid window geometry"));
                }
                context.window_geometry.insert(
                    message.sender_id,
                    Rect {
                        x,
                        y,
                        width: width as u32,
                        height: height as u32,
                    },
                );
            }
            4 => {
                let mut reader = Reader::new(&message.body);
                let received = reader.uint()?;
                if received == 0 || configure_serial.is_none() {
                    return Err(protocol_error("invalid ack_configure serial"));
                }
                // Acked up to the latest configure: the next commit shows it.
                *acked = *configure_serial == Some(received);
            }
            _ => return Err(protocol_error("unsupported xdg_surface request")),
        },
        Object::XdgPositioner(positioner) => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let size = (reader.int()?, reader.int()?);
                if size.0 <= 0 || size.1 <= 0 {
                    return Err(protocol_error("invalid positioner size"));
                }
                positioner.size = Some(size);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let rect = (reader.int()?, reader.int()?, reader.int()?, reader.int()?);
                if rect.2 <= 0 || rect.3 <= 0 {
                    return Err(protocol_error("invalid positioner anchor rectangle"));
                }
                positioner.anchor_rect = Some(rect);
            }
            3 => {
                let value = Reader::new(&message.body).uint()?;
                if value > 8 {
                    return Err(protocol_error("invalid positioner anchor"));
                }
                positioner.anchor = value;
            }
            4 => {
                let value = Reader::new(&message.body).uint()?;
                if value > 8 {
                    return Err(protocol_error("invalid positioner gravity"));
                }
                positioner.gravity = value;
            }
            5 => positioner.constraint_adjustment = Reader::new(&message.body).uint()?,
            6 => {
                let mut reader = Reader::new(&message.body);
                positioner.offset = (reader.int()?, reader.int()?);
            }
            7 => positioner.reactive = true,
            8 => {
                let mut reader = Reader::new(&message.body);
                let size = (reader.int()?, reader.int()?);
                if size.0 <= 0 || size.1 <= 0 {
                    return Err(protocol_error("invalid positioner parent size"));
                }
                positioner.parent_size = Some(size);
            }
            9 => positioner.parent_configure = Some(Reader::new(&message.body).uint()?),
            _ => return Err(protocol_error("invalid xdg_positioner opcode")),
        },
        Object::XdgToplevel {
            xdg_surface,
            title,
            app_id,
            maximized,
            fullscreen,
            parent,
            min_size,
            max_size,
            ..
        } => match message.opcode {
            0 => {
                let xdg = *xdg_surface;
                let grandparent = *parent;
                let toplevel = message.sender_id;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&toplevel);
                // Its dialogs now belong to its own parent; dialog and
                // drag objects naming it become inert.
                for object in objects.values_mut() {
                    match object {
                        Object::XdgToplevel { parent, .. } if *parent == Some(toplevel) => {
                            *parent = grandparent;
                        }
                        Object::Dialog { toplevel: target } if *target == Some(toplevel) => {
                            *target = None;
                        }
                        Object::ToplevelDrag { attached, .. }
                            if attached.is_some_and(|(target, _, _)| target == toplevel) =>
                        {
                            *attached = None;
                        }
                        _ => {}
                    }
                }
                if let Some(Object::XdgSurface { toplevel, .. }) = objects.get_mut(&xdg) {
                    *toplevel = None;
                }
                if let Some(surface) = surface {
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let toplevel = message.sender_id;
                let requested = Reader::new(&message.body).uint()?;
                let requested = (requested != 0).then_some(requested);
                if let Some(candidate) = requested {
                    if !matches!(objects.get(&candidate), Some(Object::XdgToplevel { .. })) {
                        return Err(protocol_error("xdg_toplevel parent is not an xdg_toplevel"));
                    }
                    // invalid_parent: a toplevel may not be its own ancestor.
                    let mut cursor = Some(candidate);
                    while let Some(ancestor) = cursor {
                        if ancestor == toplevel {
                            return Err(protocol_error("xdg_toplevel parent would form a loop"));
                        }
                        cursor = match objects.get(&ancestor) {
                            Some(Object::XdgToplevel { parent, .. }) => *parent,
                            _ => None,
                        };
                    }
                }
                if let Some(Object::XdgToplevel { parent, .. }) = objects.get_mut(&toplevel) {
                    *parent = requested;
                }
                sync_transient(objects, context, toplevel);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                *title = reader.string()?.chars().take(256).collect();
            }
            3 => {
                *app_id = Reader::new(&message.body)
                    .string()?
                    .chars()
                    .take(256)
                    .collect();
            }
            // A client-drawn title bar asks for Crystal's window menu at
            // (x, y) in its window geometry.
            4 => {
                let mut reader = Reader::new(&message.body);
                let _seat = reader.uint()?;
                let _serial = reader.uint()?;
                let (x, y) = (reader.int()?, reader.int()?);
                let xdg = *xdg_surface;
                if let Some(surface) = xdg_role_surface(objects, xdg) {
                    let client = context.client_id;
                    let origin = context
                        .shared
                        .locked()
                        .iter()
                        .find(|s| s.client_id == client && s.surface_id == surface)
                        .map(|s| (s.x, s.y));
                    let mut hub = context.input.locked();
                    // Only in answer to the user's input to this window.
                    let pointed = hub.pointer_focus.is_some_and(|(c, _)| c == client);
                    if let Some((wx, wy)) = origin
                        && pointed
                        && !hub.wm.is_phone()
                    {
                        hub.window_menu_requests.push_back((
                            client,
                            surface,
                            wx.saturating_add(x),
                            wy.saturating_add(y),
                        ));
                        drop(hub);
                        context.bell.ring_compositor();
                    }
                }
            }
            5 | 6 => {
                let mut reader = Reader::new(&message.body);
                let _seat = reader.uint()?;
                let serial = reader.uint()?;
                let edges = if message.opcode == 6 {
                    reader.uint()?
                } else {
                    0
                };
                let xdg = *xdg_surface;
                // Only in answer to a button press, touch, or pen tip the
                // client got and that is still down: a late request must
                // not start a drag that no release ends.
                let by = if context.last_pointer_button_serial == Some(serial) {
                    Some(None)
                } else {
                    context
                        .last_contact_serial
                        .filter(|&(down, _)| down == serial)
                        .map(|(_, contact)| Some(contact))
                };
                if let Some(surface) = xdg_role_surface(objects, xdg)
                    && let Some(contact) = by
                {
                    begin_client_drag(context, surface, message.opcode == 6, edges, contact);
                }
            }
            7 | 8 => {
                let mut reader = Reader::new(&message.body);
                let width = reader.int()?;
                let height = reader.int()?;
                if width < 0 || height < 0 {
                    return Err(protocol_error("xdg_toplevel size limit is negative"));
                }
                let next = (width as u32, height as u32);
                if message.opcode == 7 {
                    *max_size = next;
                } else {
                    *min_size = next;
                }
                let limits = (*min_size, *max_size);
                let xdg = *xdg_surface;
                if let Some(surface) = xdg_role_surface(objects, xdg) {
                    let id = (context.client_id, surface);
                    let output = unpack_size(context.output_size.load(Ordering::Acquire));
                    let now = Instant::now();
                    let mut surfaces = context.shared.locked();
                    let mut hub = context.input.locked();
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    let area = wm::work_area(output, reserved);
                    if hub.wm.set_size_limits(id, limits.0, limits.1, area)
                        && let Some(ws) = hub.wm.window(id).map(|w| w.workspace)
                    {
                        let active_ws = hub.active_workspace;
                        hub.wm
                            .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                }
            }
            13 => {
                let xdg = *xdg_surface;
                let surface = match objects.get(&xdg) {
                    Some(Object::XdgSurface { surface, .. }) => *surface,
                    _ => return Err(protocol_error("minimized toplevel lost surface")),
                };
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut hub = context.input.locked();
                if let Some(window) = surfaces.iter_mut().find(|window| {
                    window.client_id == context.client_id && window.surface_id == surface
                }) {
                    window.minimized = true;
                }
                let ws = if let Some(w) = hub.wm.window_mut((context.client_id, surface)) {
                    w.minimized = true;
                    Some(w.workspace)
                } else {
                    None
                };
                if let Some(ws) = ws {
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    let active_ws = hub.active_workspace;
                    hub.wm
                        .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                }
            }
            9..=12 => {
                let is_phone = context.input.locked().wm.is_phone();
                match message.opcode {
                    9 if !is_phone => *maximized = true,
                    10 if !is_phone => *maximized = false,
                    11 => *fullscreen = true,
                    12 => *fullscreen = false,
                    _ => {}
                }
                let xdg = *xdg_surface;
                let max = *maximized;
                let full = *fullscreen;
                // Before the initial commit the state only waits for the
                // first configure: a configure now and another after the
                // commit would resize the window twice (Firefox asks to be
                // maximized up front).
                if !context.initial_configures.contains_key(&xdg) {
                    configure_window(
                        connection,
                        objects,
                        message.sender_id,
                        xdg,
                        max,
                        full,
                        context,
                    )?;
                }
            }
            _ => return Err(protocol_error("unsupported xdg_toplevel request")),
        },
        Object::XdgPopup {
            xdg_surface,
            parent: _,
            positioner,
            geometry,
        } => match message.opcode {
            0 => {
                let xdg = *xdg_surface;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&message.sender_id);
                if let Some(Object::XdgSurface { popup, .. }) = objects.get_mut(&xdg) {
                    *popup = None;
                }
                release_popup_grab(context, message.sender_id);
                if let Some(surface) = surface {
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let seat = reader.uint()?;
                let serial = reader.uint()?;
                let xdg = *xdg_surface;
                if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                    return Err(protocol_error("popup grab seat is invalid"));
                }
                let popup = message.sender_id;
                let Some(surface) = xdg_role_surface(objects, xdg) else {
                    return Err(protocol_error("popup grab lost its surface"));
                };
                let mut hub = context.input.locked();
                let client = context.client_id;
                // A grab answers the user's own input to this client: its
                // window has the keyboard or the pointer, and the serial is
                // one the client was sent (a stale or foreign one cannot
                // take the keyboard).
                let focused = hub.keyboard_focus.is_some_and(|(c, _)| c == client)
                    || hub.pointer_focus.is_some_and(|(c, _)| c == client);
                let other = hub
                    .popup_grabs
                    .first()
                    .is_some_and(|&(c, _, _)| c != client);
                if !focused || other || serial == 0 || serial > context.serial {
                    // Dismissed at once, as the protocol allows.
                    queue_input(&mut hub, client, RoutedInput::PopupDone { popup });
                } else {
                    hub.popup_grabs.retain(|&(_, grabbed, _)| grabbed != popup);
                    hub.popup_grabs.push((client, popup, surface));
                    if context.on_output.contains(&surface) {
                        set_keyboard_focus(&mut hub, Some((client, surface)));
                    }
                }
                drop(hub);
                context.bell.ring(context.client_id);
            }
            2 => {
                let (replacement, token, constrained) = prepared_reposition
                    .take()
                    .ok_or_else(|| protocol_error("invalid popup reposition request"))?;
                *positioner = replacement;
                *geometry = constrained;
                let (x, y, width, height) = constrained;
                let xdg = *xdg_surface;
                connection.send(
                    message.sender_id,
                    0,
                    Arguments::new().int(x).int(y).int(width).int(height),
                )?;
                connection.send(message.sender_id, 2, Arguments::new().uint(token))?;
                let serial = next_serial(context);
                if let Some(Object::XdgSurface {
                    configure_serial,
                    acked,
                    ..
                }) = objects.get_mut(&xdg)
                {
                    *configure_serial = Some(serial);
                    *acked = false;
                }
                connection.send(xdg, 0, Arguments::new().uint(serial))?;
            }
            _ => return Err(protocol_error("invalid xdg_popup opcode")),
        },
        Object::Seat { version } => match (message.opcode, *version) {
            (0, version) => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_pointer");
                objects.insert(id, Object::Pointer { version });
            }
            (1, version) => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_keyboard");
                objects.insert(
                    id,
                    Object::Keyboard {
                        keymap_sent: 0,
                        version,
                    },
                );
            }
            (2, version) => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_touch");
                objects.insert(id, Object::Touch { version });
                *context
                    .input
                    .locked()
                    .touch_clients
                    .entry(context.client_id)
                    .or_default() += 1;
            }
            (3, _) => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("unsupported wl_seat request")),
        },
        // wl_touch.release
        Object::Touch { version } => {
            if message.opcode != 0 || *version < 3 {
                return Err(protocol_error("invalid wl_touch opcode"));
            }
            objects.remove(&message.sender_id);
            let mut hub = context.input.locked();
            if let Some(count) = hub.touch_clients.get_mut(&context.client_id) {
                *count = count.saturating_sub(1);
            }
        }
        Object::TabletManager | Object::TabletSeat | Object::Tablet | Object::TabletTool { .. } => {
            super::tablet::request(connection, objects, context, &message)?;
        }
        Object::PointerGestures { version } => match message.opcode {
            // get_swipe_gesture, get_pinch_gesture, get_hold_gesture (v3).
            0 | 1 | 3 => {
                if message.opcode == 3 && *version < 3 {
                    return Err(protocol_error("get_hold_gesture needs version 3"));
                }
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let pointer = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                    return Err(protocol_error("pointer gesture needs a wl_pointer"));
                }
                let (object, interface) = match message.opcode {
                    0 => (
                        Object::GestureSwipe { pointer },
                        "zwp_pointer_gesture_swipe_v1",
                    ),
                    1 => (
                        Object::GesturePinch { pointer },
                        "zwp_pointer_gesture_pinch_v1",
                    ),
                    _ => (
                        Object::GestureHold { pointer },
                        "zwp_pointer_gesture_hold_v1",
                    ),
                };
                objects.insert(id, object);
                connection.register_interface(id, interface);
            }
            // release (v2)
            2 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid zwp_pointer_gestures_v1 opcode")),
        },
        Object::GestureSwipe { .. } | Object::GesturePinch { .. } | Object::GestureHold { .. } => {
            if message.opcode != 0 {
                return Err(protocol_error("invalid pointer gesture opcode"));
            }
            objects.remove(&message.sender_id);
        }
        Object::Pointer { .. } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let surface = reader.uint()?;
                let hotspot = (reader.int()?, reader.int()?);
                {
                    // A surface shows the client's own image once it has
                    // one; no surface hides the pointer (games, video
                    // players).
                    let mut hub = context.input.locked();
                    if hub
                        .pointer_focus
                        .is_some_and(|(focus, _)| focus == context.client_id)
                    {
                        let client = context.client_id;
                        hub.client_cursor_shape =
                            (surface == 0).then_some((client, CursorShape::Hidden));
                        hub.cursor_surface = (surface != 0).then_some((client, surface, hotspot));
                        hub.client_cursor = None;
                        if let Some(image) = context.cursor_images.get(&surface) {
                            publish_cursor(&mut hub, client, image.clone(), hotspot);
                        }
                        drop(hub);
                        context.bell.ring_compositor();
                    }
                }
                if surface != 0 {
                    match objects.get_mut(&surface) {
                        Some(Object::Surface { role, .. })
                            if role.is_none() || *role == Some(SurfaceRole::Cursor) =>
                        {
                            *role = Some(SurfaceRole::Cursor);
                        }
                        Some(Object::Surface { .. }) => {
                            return Err(protocol_error("cursor surface already has a role"));
                        }
                        _ => return Err(protocol_error("cursor is not a wl_surface")),
                    }
                }
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("unsupported wl_pointer request")),
        },
        Object::Keyboard { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_keyboard request"));
            }
        }
        Object::Output { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_output request"));
            }
        }
        Object::Subcompositor => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                let parent = reader.uint()?;
                ensure_new_id(objects, id)?;
                if surface == parent {
                    return Err(protocol_error("subsurface cannot parent itself"));
                }
                if !matches!(objects.get(&parent), Some(Object::Surface { .. })) {
                    return Err(protocol_error("subsurface parent is not a surface"));
                }
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("subsurface target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Subsurface(id));
                connection.register_interface(id, "wl_subsurface");
                objects.insert(
                    id,
                    Object::Subsurface {
                        surface,
                        parent,
                        x: 0,
                        y: 0,
                        pending_position: None,
                        synchronized: true,
                    },
                );
                subsurface::stack_new_child(context, parent, surface);
                // If the client committed a buffer to this wl_surface before
                // assigning the subsurface role (Firefox/Tor Browser), drop
                // any premature window-manager tile entry it created.
                unmap_surface(context, surface);
            }
            _ => return Err(protocol_error("invalid wl_subcompositor opcode")),
        },
        Object::Subsurface {
            surface,
            parent,
            pending_position,
            synchronized,
            ..
        } => match message.opcode {
            0 => {
                let surface = *surface;
                objects.remove(&message.sender_id);
                if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) {
                    *role = None;
                }
                subsurface::end_subsurface(connection, objects, context, surface)?;
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                *pending_position = Some((reader.int()?, reader.int()?));
            }
            2 | 3 => {
                let (surface, parent) = (*surface, *parent);
                let sibling = Reader::new(&message.body).uint()?;
                if !matches!(objects.get(&sibling), Some(Object::Surface { .. })) {
                    return Err(protocol_error("subsurface sibling is not a surface"));
                }
                subsurface::restack_child(context, parent, surface, sibling, message.opcode == 2)?;
            }
            4 => *synchronized = true,
            5 => *synchronized = false,
            _ => return Err(protocol_error("invalid wl_subsurface opcode")),
        },
        Object::DecorationManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let toplevel = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&toplevel), Some(Object::XdgToplevel { .. })) {
                    return Err(protocol_error("decoration target is not an xdg_toplevel"));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::ToplevelDecoration { toplevel: existing } if *existing == toplevel)
                }) {
                    return Err(protocol_error("toplevel already has a decoration object"));
                }
                connection.register_interface(id, "zxdg_toplevel_decoration_v1");
                objects.insert(id, Object::ToplevelDecoration { toplevel });
                // Crystal prefers its own frame until the client asks otherwise.
                context.server_decorated.insert(toplevel);
                connection.send(id, 0, Arguments::new().uint(2))?;
                // Made for a window already shown (version 2): the mode
                // takes effect with a configure.
                end_decoration_configure(connection, objects, context, toplevel)?;
            }
            _ => return Err(protocol_error("invalid decoration manager opcode")),
        },
        Object::ToplevelDecoration { toplevel } => match message.opcode {
            // Without a decoration object the client draws its own frame.
            0 => {
                context.server_decorated.remove(toplevel);
                objects.remove(&message.sender_id);
            }
            // The client's choice is honoured: 1 draws its own frame
            // (client-side), 2 gets Crystal's title bar (server-side).
            1 => {
                let mut reader = Reader::new(&message.body);
                let mode = reader.uint()?;
                if mode != 1 && mode != 2 {
                    return Err(protocol_error("invalid decoration mode"));
                }
                let toplevel = *toplevel;
                if mode == 2 {
                    context.server_decorated.insert(toplevel);
                } else {
                    context.server_decorated.remove(&toplevel);
                }
                connection.send(message.sender_id, 0, Arguments::new().uint(mode))?;
                end_decoration_configure(connection, objects, context, toplevel)?;
            }
            // No preference: Crystal's.
            2 => {
                let toplevel = *toplevel;
                context.server_decorated.insert(toplevel);
                connection.send(message.sender_id, 0, Arguments::new().uint(2))?;
                end_decoration_configure(connection, objects, context, toplevel)?;
            }
            _ => return Err(protocol_error("invalid toplevel decoration opcode")),
        },
        Object::ColorRepresentationManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "color representation target is not a surface",
                    ));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::ColorRepresentation { surface: s } if *s == Some(surface))
                }) {
                    return Err(protocol_error(
                        "surface_exists: the surface has a color representation",
                    ));
                }
                objects.insert(
                    id,
                    Object::ColorRepresentation {
                        surface: Some(surface),
                    },
                );
                connection.register_interface(id, "wp_color_representation_surface_v1");
            }
            _ => {
                return Err(protocol_error(
                    "invalid wp_color_representation_manager_v1 opcode",
                ));
            }
        },
        // Only what was advertised is accepted, and every format Crystal
        // takes is RGB, so a commit can never mismatch: nothing to store.
        Object::ColorRepresentation { surface } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
                return Ok(());
            }
            if surface.is_none() {
                return Err(protocol_error("inert: the surface is gone"));
            }
            let mut reader = Reader::new(&message.body);
            match message.opcode {
                1 if reader.uint()? == 0 => {}
                1 => {
                    return Err(protocol_error(
                        "alpha_mode: only premultiplied electrical alpha",
                    ));
                }
                2 if (reader.uint()?, reader.uint()?) == (1, 1) => {}
                2 => return Err(protocol_error("coefficients: only identity, full range")),
                3 if (1..=6).contains(&reader.uint()?) => {}
                3 => return Err(protocol_error("chroma_location: invalid chroma location")),
                _ => {
                    return Err(protocol_error(
                        "invalid wp_color_representation_surface_v1 opcode",
                    ));
                }
            }
        }
        Object::BackgroundEffectManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("background effect target is not a surface"));
                }
                if objects.values().any(
                    |object| matches!(object, Object::BackgroundEffect { surface: s } if *s == Some(surface)),
                ) {
                    return Err(protocol_error(
                        "background_effect_exists: the surface has a background effect",
                    ));
                }
                objects.insert(
                    id,
                    Object::BackgroundEffect {
                        surface: Some(surface),
                    },
                );
                connection.register_interface(id, "ext_background_effect_surface_v1");
            }
            _ => {
                return Err(protocol_error(
                    "invalid ext_background_effect_manager_v1 opcode",
                ));
            }
        },
        Object::BackgroundEffect { surface } => {
            let surface = *surface;
            let regions = match message.opcode {
                // destroy: the blur goes with the next commit.
                0 => {
                    objects.remove(&message.sender_id);
                    Vec::new()
                }
                1 => {
                    if surface.is_none() {
                        return Err(protocol_error(
                            "surface_destroyed: the blur's surface is gone",
                        ));
                    }
                    let region = Reader::new(&message.body).uint()?;
                    match region {
                        0 => Vec::new(),
                        id => match objects.get(&id) {
                            Some(Object::Region { rectangles }) => blur_regions(rectangles),
                            _ => return Err(protocol_error("set_blur_region needs a wl_region")),
                        },
                    }
                }
                _ => {
                    return Err(protocol_error(
                        "invalid ext_background_effect_surface_v1 opcode",
                    ));
                }
            };
            if let Some(surface) = surface
                && let Some(Object::Surface {
                    glass_regions,
                    glass_dirty,
                    ..
                }) = objects.get_mut(&surface)
            {
                *glass_regions = regions;
                *glass_dirty = true;
            }
        }
        Object::InputTimestampsManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            // get_keyboard_timestamps, get_pointer_timestamps,
            // get_touch_timestamps. Crystal has no touch device for clients
            // yet: those stamp nothing.
            1..=3 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let target = reader.uint()?;
                ensure_new_id(objects, id)?;
                let valid = matches!(
                    (message.opcode, objects.get(&target)),
                    (1, Some(Object::Keyboard { .. }))
                        | (2, Some(Object::Pointer { .. }))
                        | (3, Some(Object::Touch { .. }))
                );
                if !valid {
                    return Err(protocol_error("input timestamps target has the wrong type"));
                }
                objects.insert(id, Object::InputTimestamps { target });
                connection.register_interface(id, "zwp_input_timestamps_v1");
                context.timestamp_objects += 1;
            }
            _ => {
                return Err(protocol_error(
                    "invalid zwp_input_timestamps_manager_v1 opcode",
                ));
            }
        },
        Object::InputTimestamps { .. } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
                context.timestamp_objects = context.timestamp_objects.saturating_sub(1);
            }
            _ => return Err(protocol_error("invalid zwp_input_timestamps_v1 opcode")),
        },
        Object::ForeignExporter { v2 } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let v2 = *v2;
                super::foreign::export(connection, objects, context, &message.body, v2)?;
            }
            _ => return Err(protocol_error("invalid zxdg_exporter opcode")),
        },
        Object::ForeignImporter { v2 } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let v2 = *v2;
                super::foreign::import(connection, objects, context, &message.body, v2)?;
            }
            _ => return Err(protocol_error("invalid zxdg_importer opcode")),
        },
        Object::ForeignExported { handle, .. } => match message.opcode {
            0 => {
                let handle = std::mem::take(handle);
                objects.remove(&message.sender_id);
                super::foreign::unexport(context, &handle);
            }
            _ => return Err(protocol_error("invalid zxdg_exported opcode")),
        },
        Object::ForeignImported { .. } => match message.opcode {
            0 => super::foreign::unimport(objects, context, message.sender_id),
            1 => super::foreign::set_parent_of(objects, context, message.sender_id, &message.body)?,
            _ => return Err(protocol_error("invalid zxdg_imported opcode")),
        },
        Object::FifoManager | Object::CommitTimingManager => {
            let timer = matches!(
                objects.get(&message.sender_id),
                Some(Object::CommitTimingManager)
            );
            match message.opcode {
                0 => {
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let mut reader = Reader::new(&message.body);
                    let id = reader.uint()?;
                    let surface = reader.uint()?;
                    ensure_new_id(objects, id)?;
                    super::fifo::ensure_unique(objects, surface, timer)?;
                    let surface = Some(surface);
                    let (object, interface) = if timer {
                        (Object::CommitTimer { surface }, "wp_commit_timer_v1")
                    } else {
                        (Object::Fifo { surface }, "wp_fifo_v1")
                    };
                    objects.insert(id, object);
                    connection.register_interface(id, interface);
                }
                _ => {
                    return Err(protocol_error(
                        "invalid fifo or commit timing manager opcode",
                    ));
                }
            }
        }
        Object::Fifo { surface } => match message.opcode {
            0 | 1 => {
                let surface = *surface;
                super::fifo::barrier(context, surface, message.opcode == 1)?;
            }
            2 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid wp_fifo_v1 opcode")),
        },
        Object::CommitTimer { surface } => match message.opcode {
            0 => {
                let surface = *surface;
                super::fifo::set_timestamp(context, surface, &message.body)?;
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid wp_commit_timer_v1 opcode")),
        },
        Object::PointerWarp => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let pointer = reader.uint()?;
                let x = f64::from(reader.int()?) / 256.0;
                let y = f64::from(reader.int()?) / 256.0;
                let serial = reader.uint()?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. }))
                    || !matches!(objects.get(&pointer), Some(Object::Pointer { .. }))
                {
                    return Err(protocol_error("warp_pointer needs a surface and a pointer"));
                }
                super::constraints::warp(context, surface, x, y, serial);
            }
            _ => return Err(protocol_error("invalid wp_pointer_warp_v1 opcode")),
        },
        Object::XdgOutputManager { version } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let output = reader.uint()?;
                ensure_new_id(objects, id)?;
                let Some(&Object::Output {
                    version: output_version,
                }) = objects.get(&output)
                else {
                    return Err(protocol_error("get_xdg_output of a non-output"));
                };
                objects.insert(id, Object::XdgOutput { output, version });
                connection.register_interface(id, "zxdg_output_v1");
                let logical_size = context.output_size.load(Ordering::Acquire);
                send_xdg_output(connection, id, version, logical_size, true)?;
                // Version 3 ends the set with the output's own done.
                if version >= 3 && output_version >= 2 {
                    connection.send(output, 2, Arguments::new())?;
                }
            }
            _ => return Err(protocol_error("invalid zxdg_output_manager_v1 opcode")),
        },
        Object::XdgOutput { .. } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid zxdg_output_v1 opcode")),
        },
        Object::Fixes => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            // `destroy_registry`: no more events on it, and its id is free.
            1 => {
                let registry = Reader::new(&message.body).uint()?;
                if !matches!(objects.get(&registry), Some(Object::Registry)) {
                    return Err(protocol_error(
                        "wl_fixes.destroy_registry of a non-registry",
                    ));
                }
                objects.remove(&registry);
                connection.unregister_interface(registry);
                connection.send(1, 1, Arguments::new().uint(registry))?;
            }
            // `ack_global_remove` (version 2): Crystal never removes a
            // global, so any acknowledgement names one that was not.
            2 => return Err(protocol_error("invalid_ack_remove: no global was removed")),
            _ => return Err(protocol_error("invalid wl_fixes opcode")),
        },
        Object::Presentation => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let id = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "presentation feedback target is not a surface",
                    ));
                }
                connection.register_interface(id, "wp_presentation_feedback");
                objects.insert(id, Object::PresentationFeedback);
                context
                    .feedback_requests
                    .entry(surface)
                    .or_default()
                    .push(id);
            }
            _ => return Err(protocol_error("invalid wp_presentation opcode")),
        },
        Object::PresentationFeedback => {
            return Err(protocol_error(
                "wp_presentation_feedback accepts no requests",
            ));
        }
        Object::ContentTypeManager
        | Object::ContentType { .. }
        | Object::TearingControlManager
        | Object::TearingControl { .. } => {
            presentation_hints::dispatch(connection, objects, &message, &mut context.hints)?;
        }
        Object::AlphaModifier => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "wp_alpha_modifier_v1 target is not a wl_surface",
                    ));
                }
                if context.alpha_modifiers.contains_key(&surface) {
                    return Err(protocol_error(
                        "wl_surface already has a wp_alpha_modifier_surface_v1",
                    ));
                }
                context.alpha_modifiers.insert(surface, id);
                connection.register_interface(id, "wp_alpha_modifier_surface_v1");
                objects.insert(
                    id,
                    Object::AlphaModifierSurface {
                        surface: Some(surface),
                    },
                );
            }
            _ => return Err(protocol_error("invalid wp_alpha_modifier_v1 opcode")),
        },
        Object::AlphaModifierSurface { surface } => {
            let surface = *surface;
            match (message.opcode, surface) {
                // The multiplier returns to opaque on the surface's next commit.
                (0, surface) => {
                    objects.remove(&message.sender_id);
                    if let Some(surface) = surface {
                        context.alpha_modifiers.remove(&surface);
                        context.pending_alpha.insert(surface, u32::MAX);
                    }
                }
                (1, Some(surface)) => {
                    let factor = Reader::new(&message.body).uint()?;
                    context.pending_alpha.insert(surface, factor);
                }
                (1, None) => {
                    return Err(protocol_error(
                        "wp_alpha_modifier_surface_v1 surface was destroyed",
                    ));
                }
                _ => {
                    return Err(protocol_error(
                        "invalid wp_alpha_modifier_surface_v1 opcode",
                    ));
                }
            }
        }
        Object::ToplevelTagManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 | 2 => {
                let mut reader = Reader::new(&message.body);
                let toplevel = reader.uint()?;
                let text = reader.string()?;
                let Some(Object::XdgToplevel { tag, .. }) = objects.get_mut(&toplevel) else {
                    return Err(protocol_error(
                        "xdg_toplevel_tag_manager_v1 target is not an xdg_toplevel",
                    ));
                };
                // The description is for people choosing a rule; Crystal
                // has no rules editor yet, so only the tag is kept.
                if message.opcode == 1 {
                    let mut end = text.len().min(MAX_TOPLEVEL_TAG);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    tag.clear();
                    tag.push_str(&text[..end]);
                }
            }
            _ => {
                return Err(protocol_error("invalid xdg_toplevel_tag_manager_v1 opcode"));
            }
        },
        Object::SystemBell => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let surface = Reader::new(&message.body).uint()?;
                if surface != 0 && !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "xdg_system_bell_v1 target is not a wl_surface",
                    ));
                }
                // Rings between two shell updates sound once.
                let mut hub = context.input.locked();
                hub.system_bell = Some((context.client_id, surface));
                if hub.visual_bell {
                    hub.bell_flash = true;
                    drop(hub);
                    context.bell.ring_compositor();
                }
            }
            _ => return Err(protocol_error("invalid xdg_system_bell_v1 opcode")),
        },
        Object::SessionManager { stable } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                // get_session(id: new_id, reason: uint, session: string [allow-null])
                let stable = *stable;
                let mut reader = Reader::new(&message.body);
                let new_id = reader.uint()?;
                ensure_new_id(objects, new_id)?;
                let reason = reader.uint()?;
                if stable && !(1..=3).contains(&reason) {
                    return Err(protocol_error("invalid_reason: unknown session reason"));
                }
                let requested = reader.string().unwrap_or_default().to_owned();
                let (session_id, restored) = {
                    let mut input = context.input.locked();
                    // One client at a time holds a session.
                    if !requested.is_empty()
                        && input
                            .session_owners
                            .get(&requested)
                            .is_some_and(|&owner| owner != context.client_id)
                    {
                        return Err(protocol_error("in_use: the session is already in use"));
                    }
                    if !requested.is_empty()
                        && input.session_store.sessions.contains_key(&requested)
                    {
                        (requested, true)
                    } else {
                        // A new id no other app can guess, so none can take
                        // this one's windows.
                        let id = match activation_token() {
                            Some(token) => format!("crystal-{token}"),
                            None => {
                                input.next_session_id = input.next_session_id.wrapping_add(1);
                                format!(
                                    "crystal-{:x}-{:x}",
                                    context.client_id, input.next_session_id
                                )
                            }
                        };
                        input.session_store.sessions.entry(id.clone()).or_default();
                        (id, false)
                    }
                };
                const MAX_SESSION_OWNERS: usize = 256;
                {
                    let mut input = context.input.locked();
                    if input.session_owners.len() < MAX_SESSION_OWNERS {
                        input
                            .session_owners
                            .insert(session_id.clone(), context.client_id);
                    }
                }
                connection.register_interface(
                    new_id,
                    if stable {
                        "xdg_session_v1"
                    } else {
                        "xx_session_v1"
                    },
                );
                objects.insert(
                    new_id,
                    Object::Session {
                        stable,
                        session_id: session_id.clone(),
                    },
                );
                if restored {
                    // restored (event 1)
                    connection.send(new_id, 1, Arguments::new())?;
                } else {
                    // created(id: string) (event 0)
                    connection.send(new_id, 0, Arguments::new().string(&session_id))?;
                }
            }
            _ => return Err(protocol_error("invalid session manager opcode")),
        },
        Object::Session { stable, session_id } => match message.opcode {
            0 | 1 => {
                let sid = session_id.clone();
                objects.remove(&message.sender_id);
                let mut input = context.input.locked();
                if message.opcode == 1 {
                    input.session_store.remove_session(&sid);
                }
                input.session_owners.remove(&sid);
            }
            2 | 3 => {
                // 2 = add_toplevel(id, toplevel, name), 3 = restore_toplevel(id, toplevel, name)
                let stable = *stable;
                let sid = session_id.clone();
                let mut reader = Reader::new(&message.body);
                let new_id = reader.uint()?;
                ensure_new_id(objects, new_id)?;
                let toplevel = reader.uint()?;
                let name = reader.string()?.to_owned();
                let surface_id = match objects.get(&toplevel) {
                    Some(Object::XdgToplevel { xdg_surface, .. }) => match objects.get(xdg_surface)
                    {
                        Some(Object::XdgSurface { surface, .. }) => *surface,
                        _ => {
                            return Err(protocol_error("session toplevel has no xdg_surface"));
                        }
                    },
                    _ => {
                        return Err(protocol_error("session target is not an xdg_toplevel"));
                    }
                };
                let win_id = (context.client_id, surface_id);
                if stable {
                    if name.is_empty() {
                        return Err(protocol_error("invalid_name: empty toplevel name"));
                    }
                    let input = context.input.locked();
                    if input.session_bindings.contains_key(&win_id) {
                        return Err(protocol_error("already_added: toplevel is in a session"));
                    }
                    if input
                        .session_bindings
                        .values()
                        .any(|(s, n)| *s == sid && *n == name)
                    {
                        return Err(protocol_error("name_in_use: toplevel name is in use"));
                    }
                    drop(input);
                    if message.opcode == 3 && surface_mapped(context, surface_id) {
                        return Err(protocol_error("already_mapped: restore before mapping"));
                    }
                }
                connection.register_interface(
                    new_id,
                    if stable {
                        "xdg_toplevel_session_v1"
                    } else {
                        "xx_toplevel_session_v1"
                    },
                );
                objects.insert(
                    new_id,
                    Object::ToplevelSession {
                        stable,
                        session_id: sid.clone(),
                        name: name.clone(),
                        window: win_id,
                    },
                );
                let mut input = context.input.locked();
                input
                    .session_bindings
                    .insert(win_id, (sid.clone(), name.clone()));
                if message.opcode == 3
                    && input.session_restore
                    && let Some(saved) = input
                        .session_store
                        .get_session_toplevel(&sid, &name)
                        .cloned()
                {
                    input.pending_session_restore.insert(win_id, saved);
                    drop(input);
                    // restored (event 0): the old protocol names the toplevel.
                    let args = if stable {
                        Arguments::new()
                    } else {
                        Arguments::new().uint(toplevel)
                    };
                    connection.send(new_id, 0, args)?;
                }
            }
            // xdg_session_v1.remove_toplevel(name)
            4 if *stable => {
                let sid = session_id.clone();
                let name = Reader::new(&message.body).string()?.to_owned();
                let mut input = context.input.locked();
                input.session_store.remove_session_toplevel(&sid, &name);
                input
                    .session_bindings
                    .retain(|_, (s, n)| !(*s == sid && *n == name));
            }
            _ => return Err(protocol_error("invalid session opcode")),
        },
        Object::ToplevelSession {
            stable,
            session_id,
            name,
            window,
        } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            // xdg_toplevel_session_v1.rename(name)
            1 if *stable => {
                let new_name = Reader::new(&message.body).string()?.to_owned();
                if new_name.is_empty() {
                    return Err(protocol_error("invalid_name: empty toplevel name"));
                }
                let (sid, old, window) = (session_id.clone(), name.clone(), *window);
                let mut input = context.input.locked();
                if new_name != old
                    && input
                        .session_bindings
                        .values()
                        .any(|(s, n)| *s == sid && *n == new_name)
                {
                    return Err(protocol_error("name_in_use: toplevel name is in use"));
                }
                if let Some(saved) = input
                    .session_store
                    .get_session_toplevel(&sid, &old)
                    .cloned()
                {
                    input.session_store.remove_session_toplevel(&sid, &old);
                    input
                        .session_store
                        .put_session_toplevel(&sid, &new_name, saved);
                }
                if let Some(binding) = input.session_bindings.get_mut(&window) {
                    binding.1 = new_name.clone();
                }
                drop(input);
                if let Some(Object::ToplevelSession { name, .. }) =
                    objects.get_mut(&message.sender_id)
                {
                    *name = new_name;
                }
            }
            // xx_toplevel_session_v1.remove
            1 => {
                let sid = session_id.clone();
                let tl_name = name.clone();
                context
                    .input
                    .locked()
                    .session_store
                    .remove_session_toplevel(&sid, &tl_name);
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid toplevel session opcode")),
        },
        Object::WmDialog => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let toplevel = reader.uint()?;
                ensure_new_id(objects, id)?;
                match objects.get_mut(&toplevel) {
                    Some(Object::XdgToplevel { dialog: true, .. }) => {
                        return Err(protocol_error("xdg_toplevel already has an xdg_dialog_v1"));
                    }
                    Some(Object::XdgToplevel { dialog, .. }) => *dialog = true,
                    _ => {
                        return Err(protocol_error(
                            "xdg_dialog_v1 target is not an xdg_toplevel",
                        ));
                    }
                }
                connection.register_interface(id, "xdg_dialog_v1");
                objects.insert(
                    id,
                    Object::Dialog {
                        toplevel: Some(toplevel),
                    },
                );
            }
            _ => return Err(protocol_error("invalid xdg_wm_dialog_v1 opcode")),
        },
        Object::Dialog { toplevel } => {
            let target = *toplevel;
            let modal = match message.opcode {
                // Destroying the dialog object unapplies its effects.
                0 => {
                    objects.remove(&message.sender_id);
                    false
                }
                1 => true,
                2 => false,
                _ => return Err(protocol_error("invalid xdg_dialog_v1 opcode")),
            };
            if let Some(target) = target
                && let Some(Object::XdgToplevel {
                    dialog,
                    modal: current,
                    ..
                }) = objects.get_mut(&target)
            {
                *current = modal;
                if message.opcode == 0 {
                    *dialog = false;
                }
                sync_transient(objects, context, target);
            }
        }
        Object::ToplevelIconManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "xdg_toplevel_icon_v1");
                objects.insert(
                    id,
                    Object::ToplevelIcon {
                        name: None,
                        buffers: Vec::new(),
                        immutable: false,
                    },
                );
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let toplevel = reader.uint()?;
                let icon = reader.uint()?;
                if !matches!(objects.get(&toplevel), Some(Object::XdgToplevel { .. })) {
                    return Err(protocol_error(
                        "toplevel icon target is not an xdg_toplevel",
                    ));
                }
                let resolved = if icon == 0 {
                    None
                } else {
                    let Some(Object::ToplevelIcon {
                        name,
                        buffers,
                        immutable,
                    }) = objects.get_mut(&icon)
                    else {
                        return Err(protocol_error(
                            "toplevel icon is not an xdg_toplevel_icon_v1",
                        ));
                    };
                    *immutable = true;
                    let name = name.clone();
                    let buffers = buffers.clone();
                    load_toplevel_icon(objects, name, &buffers)?
                };
                if let Some(Object::XdgToplevel { icon, .. }) = objects.get_mut(&toplevel) {
                    *icon = Some(resolved);
                }
            }
            _ => {
                return Err(protocol_error(
                    "invalid xdg_toplevel_icon_manager_v1 opcode",
                ));
            }
        },
        Object::ToplevelIcon {
            name,
            buffers,
            immutable,
        } => {
            if message.opcode != 0 && *immutable {
                return Err(protocol_error("xdg_toplevel_icon_v1 is immutable"));
            }
            match message.opcode {
                0 => {
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let value = Reader::new(&message.body).string()?;
                    if value.is_empty() || value.len() > 256 {
                        return Err(protocol_error("invalid toplevel icon name"));
                    }
                    *name = Some(value.to_owned());
                }
                2 => {
                    let mut reader = Reader::new(&message.body);
                    let buffer = reader.uint()?;
                    let scale = reader.int()?;
                    if buffers.len() >= 16 {
                        return Err(protocol_error("too many toplevel icon buffers"));
                    }
                    let mut entries = std::mem::take(buffers);
                    let size = match objects.get(&buffer) {
                        Some(Object::Buffer(shm))
                            if shm.width == shm.height
                                && shm.width <= MAX_TOPLEVEL_ICON_BUFFER
                                && scale >= 1 =>
                        {
                            shm.width
                        }
                        _ => return Err(protocol_error("invalid toplevel icon buffer")),
                    };
                    // A buffer of the same size and scale replaces the old one.
                    entries.retain(|&(old, old_scale)| {
                        old_scale != scale
                            || !matches!(objects.get(&old), Some(Object::Buffer(b)) if b.width == size)
                    });
                    entries.push((buffer, scale));
                    if let Some(Object::ToplevelIcon { buffers, .. }) =
                        objects.get_mut(&message.sender_id)
                    {
                        *buffers = entries;
                    }
                }
                _ => return Err(protocol_error("invalid xdg_toplevel_icon_v1 opcode")),
            }
        }
        Object::ToplevelDragManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let source = reader.uint()?;
                ensure_new_id(objects, id)?;
                match objects.get(&source) {
                    Some(Object::DataSource {
                        usage: DataSourceUse::Unused,
                        ..
                    }) => {}
                    _ => return Err(protocol_error("toplevel drag source is invalid")),
                }
                if objects.values().any(
                    |object| matches!(object, Object::ToplevelDrag { source: used, .. } if *used == source),
                ) {
                    return Err(protocol_error("data source already has a toplevel drag"));
                }
                connection.register_interface(id, "xdg_toplevel_drag_v1");
                objects.insert(
                    id,
                    Object::ToplevelDrag {
                        source,
                        attached: None,
                    },
                );
            }
            _ => {
                return Err(protocol_error(
                    "invalid xdg_toplevel_drag_manager_v1 opcode",
                ));
            }
        },
        Object::ToplevelDrag { source, attached } => {
            let source = *source;
            let previous = *attached;
            match message.opcode {
                0 => {
                    if drag_in_progress(context, source) {
                        return Err(protocol_error("toplevel drag destroyed during its drag"));
                    }
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let mut reader = Reader::new(&message.body);
                    let toplevel = reader.uint()?;
                    let offset = (reader.int()?, reader.int()?);
                    let Some(surface) = toplevel_surface(objects, toplevel) else {
                        return Err(protocol_error(
                            "toplevel drag target is not an xdg_toplevel",
                        ));
                    };
                    if let Some((old, _, _)) = previous
                        && old != toplevel
                        && toplevel_surface(objects, old)
                            .is_some_and(|old| surface_mapped(context, old))
                    {
                        return Err(protocol_error("a mapped toplevel is already attached"));
                    }
                    if let Some(Object::ToplevelDrag { attached, .. }) =
                        objects.get_mut(&message.sender_id)
                    {
                        *attached = Some((toplevel, offset.0, offset.1));
                    }
                    let mut clipboard = context.clipboard.locked();
                    if let Some(drag) = clipboard.drag.as_mut()
                        && !drag.dropped
                        && drag.source.as_ref().is_some_and(|drag_source| {
                            drag_source.client == context.client_id && drag_source.source == source
                        })
                    {
                        drag.toplevel = Some(DraggedToplevel { surface, offset });
                    }
                }
                _ => return Err(protocol_error("invalid xdg_toplevel_drag_v1 opcode")),
            }
        }
        Object::Viewporter => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("viewport target is not a surface"));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::Viewport { surface: existing, .. } if *existing == surface)
                }) {
                    return Err(protocol_error("surface already has a viewport"));
                }
                connection.register_interface(id, "wp_viewport");
                objects.insert(
                    id,
                    Object::Viewport {
                        surface,
                        source: None,
                        destination: None,
                    },
                );
            }
            _ => return Err(protocol_error("invalid wp_viewporter opcode")),
        },
        Object::Viewport {
            surface: _,
            source,
            destination,
        } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                // `wl_fixed` (24.8) values: all -1.0 unsets the source.
                const MINUS_ONE: i32 = -256;
                let mut reader = Reader::new(&message.body);
                let candidate = (reader.int()?, reader.int()?, reader.int()?, reader.int()?);
                let unset = candidate == (MINUS_ONE, MINUS_ONE, MINUS_ONE, MINUS_ONE);
                if !unset
                    && (candidate.0 < 0 || candidate.1 < 0 || candidate.2 <= 0 || candidate.3 <= 0)
                {
                    return Err(protocol_error("invalid viewport source"));
                }
                *source = (!unset).then_some(candidate);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let candidate = (reader.int()?, reader.int()?);
                let unset = candidate == (-1, -1);
                if !unset && (candidate.0 <= 0 || candidate.1 <= 0) {
                    return Err(protocol_error("invalid viewport destination"));
                }
                *destination = (!unset).then_some(candidate);
            }
            _ => return Err(protocol_error("invalid wp_viewport opcode")),
        },
        Object::DataDeviceManager { version } => match message.opcode {
            0 => {
                let manager_version = *version;
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_data_source");
                objects.insert(
                    id,
                    Object::DataSource {
                        version: manager_version,
                        mime_types: Vec::new(),
                        actions: None,
                        usage: DataSourceUse::Unused,
                    },
                );
            }
            1 => {
                let manager_version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let seat = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                    return Err(protocol_error("data device seat is invalid"));
                }
                connection.register_interface(id, "wl_data_device");
                objects.insert(
                    id,
                    Object::DataDevice {
                        version: manager_version,
                    },
                );
                // The selection is sent just before keyboard focus enters
                // (and while focused), never to an unfocused client: Qt 6
                // crashes on a selection that arrives during startup.
                let focused = {
                    let hub = context.input.locked();
                    hub.keyboard_grab
                        .or(hub.keyboard_focus)
                        .is_some_and(|(client, _)| client == context.client_id)
                };
                let mut clipboard = context.clipboard.locked();
                clipboard.devices.insert(context.client_id);
                let selection = clipboard.selection.clone();
                if focused {
                    clipboard.push(context.client_id, ClipboardEvent::Selection(selection));
                }
            }
            // `release` (version 4).
            2 if *version >= 4 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid data device manager opcode")),
        },
        Object::DataSource {
            version,
            mime_types,
            actions,
            usage,
        } => match message.opcode {
            0 => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if mime_type.is_empty() || mime_type.len() > 256 {
                    return Err(protocol_error("invalid data source MIME type"));
                }
                if !mime_types.iter().any(|existing| existing == &mime_type) {
                    if mime_types.len() >= 64 {
                        return Err(protocol_error("invalid data source MIME type"));
                    }
                    mime_types.push(mime_type);
                }
            }
            1 => {
                let source = message.sender_id;
                objects.remove(&message.sender_id);
                let mut clipboard = context.clipboard.locked();
                clipboard.promote_or_clear_client_selection(context.client_id, Some(source));
                if clipboard.drag.as_ref().is_some_and(|drag| {
                    drag.source.as_ref().is_some_and(|drag_source| {
                        drag_source.client == context.client_id && drag_source.source == source
                    })
                }) {
                    cancel_drag(&mut clipboard);
                }
            }
            2 => {
                let requested = Reader::new(&message.body).uint()?;
                if *version < 3
                    || requested == 0
                    || requested & !7 != 0
                    || actions.is_some()
                    || *usage != DataSourceUse::Unused
                {
                    return Err(protocol_error("invalid data source actions"));
                }
                *actions = Some(requested);
            }
            _ => return Err(protocol_error("invalid data source opcode")),
        },
        Object::DataDevice { version: _ } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let source = reader.uint()?;
                let origin = reader.uint()?;
                let icon = reader.uint()?;
                let serial = reader.uint()?;
                if !matches!(objects.get(&origin), Some(Object::Surface { .. })) {
                    return Err(protocol_error("drag origin is not a client surface"));
                }
                // A drag answers a press the client got on a surface the
                // pointer is still over (a subsurface or popup of the same
                // client counts). Anything else is refused, not fatal: the
                // source is cancelled.
                let pointer_here = context
                    .input
                    .locked()
                    .pointer_focus
                    .is_some_and(|(client, _)| client == context.client_id);
                if !pointer_here || context.last_pointer_button_serial != Some(serial) {
                    if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                        connection.send(source, 2, Arguments::new())?;
                    }
                    return Ok(());
                }
                if icon != 0 {
                    let Some(Object::Surface { role, .. }) = objects.get_mut(&icon) else {
                        return Err(protocol_error("drag icon is not a client surface"));
                    };
                    if role.is_some() || icon == origin {
                        return Err(protocol_error("drag icon already has a role"));
                    }
                    *role = Some(SurfaceRole::DragIcon);
                    // An icon committed before the drag started was mapped
                    // without a role. It is an overlay at the pointer now,
                    // never a window or a drop target.
                    let mut surfaces = context.shared.locked();
                    if let Some(snapshot) = surfaces.iter_mut().find(|snapshot| {
                        snapshot.client_id == context.client_id && snapshot.surface_id == icon
                    }) {
                        let input = context.input.locked();
                        snapshot.kind = SurfaceKind::Overlay;
                        snapshot.x = input.pointer_x as i32;
                        snapshot.y = input.pointer_y as i32;
                    }
                }
                let descriptor = if source == 0 {
                    None
                } else {
                    let Some(Object::DataSource {
                        version,
                        mime_types,
                        actions,
                        usage,
                        ..
                    }) = objects.get_mut(&source)
                    else {
                        return Err(protocol_error("drag source is invalid"));
                    };
                    if *usage != DataSourceUse::Unused
                        || mime_types.is_empty()
                        || (*version >= 3 && actions.is_none())
                    {
                        return Err(protocol_error("drag source was already used or is empty"));
                    }
                    *usage = DataSourceUse::Drag;
                    Some(SelectionDescriptor {
                        client: context.client_id,
                        source,
                        mime_types: mime_types.clone(),
                        actions: actions.unwrap_or(1),
                        compositor_text: None,
                        compositor_bytes: None,
                    })
                };
                // A toplevel attached before the drag starts follows it.
                let attached_toplevel = objects
                    .values()
                    .find_map(|object| match object {
                        Object::ToplevelDrag {
                            source: dragged,
                            attached: Some((toplevel, x, y)),
                        } if source != 0 && *dragged == source => Some((*toplevel, (*x, *y))),
                        _ => None,
                    })
                    .and_then(|(toplevel, offset)| {
                        toplevel_surface(objects, toplevel)
                            .map(|surface| DraggedToplevel { surface, offset })
                    });
                let mut clipboard = context.clipboard.locked();
                if clipboard.drag.is_some() {
                    return Err(protocol_error("another drag is already active"));
                }
                clipboard.drag = Some(DragDescriptor {
                    source: descriptor,
                    origin_client: context.client_id,
                    origin_surface: origin,
                    icon_surface: (icon != 0).then_some(icon),
                    icon_offset: (0, 0),
                    target: None,
                    dropped: false,
                    toplevel: attached_toplevel,
                    copy: ctrl_held(context.input.locked().depressed_modifiers),
                });
                context.last_pointer_button_serial = None;
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let source = reader.uint()?;
                let _serial = reader.uint()?;
                let (selection, capture_mime, previous_usage) = if source == 0 {
                    (None, None, DataSourceUse::Unused)
                } else {
                    if objects.values().any(|object| {
                        matches!(object, Object::ToplevelDrag { source: dragged, .. } if *dragged == source)
                    }) {
                        return Err(protocol_error("toplevel drag source used as a selection"));
                    }
                    let Some(Object::DataSource {
                        mime_types, usage, ..
                    }) = objects.get(&source)
                    else {
                        return Err(protocol_error("selection source is invalid"));
                    };
                    let previous_usage = *usage;
                    if previous_usage == DataSourceUse::Drag {
                        return Err(protocol_error("selection source was already used"));
                    }
                    if mime_types.is_empty() {
                        (None, None, previous_usage)
                    } else if mime_types.iter().any(|mime| mime == PASSWORD_MANAGER_HINT) {
                        // A secret: offered to peers, never captured.
                        (
                            Some(SelectionDescriptor {
                                client: context.client_id,
                                source,
                                mime_types: mime_types.clone(),
                                actions: 0,
                                compositor_text: None,
                                compositor_bytes: None,
                            }),
                            None,
                            previous_usage,
                        )
                    } else {
                        // Files and images first: their apps offer a text
                        // form too, which would lose what was copied.
                        let capture_mime = [
                            "text/uri-list",
                            "image/png",
                            "text/plain;charset=utf-8",
                            "UTF8_STRING",
                            "text/plain",
                            "TEXT",
                        ]
                        .into_iter()
                        .find(|candidate| mime_types.iter().any(|mime| mime == candidate))
                        .map(str::to_owned);
                        (
                            Some(SelectionDescriptor {
                                client: context.client_id,
                                source,
                                mime_types: mime_types.clone(),
                                actions: 0,
                                compositor_text: None,
                                compositor_bytes: None,
                            }),
                            capture_mime,
                            previous_usage,
                        )
                    }
                };
                if !may_set_selection(context) {
                    // Refused: the app neither has focus nor runs under the
                    // focused window. Its source is cancelled at once.
                    if source != 0 {
                        if previous_usage == DataSourceUse::Unused {
                            context
                                .clipboard
                                .locked()
                                .push(context.client_id, ClipboardEvent::Cancelled { source });
                        }
                        if let Some(Object::DataSource { usage, .. }) = objects.get_mut(&source) {
                            *usage = DataSourceUse::Selection {
                                captured: false,
                                published: true,
                            };
                        }
                    }
                    return Ok(());
                }
                let secret = capture_mime.is_none()
                    && selection.as_ref().is_some_and(|descriptor| {
                        descriptor
                            .mime_types
                            .iter()
                            .any(|mime| mime == PASSWORD_MANAGER_HINT)
                    });
                let shell_ready = capture_mime.is_some() && context.input.locked().shell_ready;
                let mut clipboard = context.clipboard.locked();
                // GTK 3 (and Gecko browsers via GTK 3) appends targets such as
                // SAVE_TARGETS to the active wl_data_source and calls
                // set_selection again with the same source. Update the active
                // selection's MIME types in place instead of disconnecting the
                // client, and ignore stale follow-ups if the source was
                // already superseded.
                if let DataSourceUse::Selection {
                    captured,
                    published: true,
                } = previous_usage
                {
                    let is_current = clipboard.selection.as_ref().is_some_and(|current| {
                        current.client == context.client_id && current.source == source
                    });
                    if !is_current {
                        return Ok(());
                    }
                    let unchanged = clipboard.selection.as_ref().is_some_and(|current| {
                        selection
                            .as_ref()
                            .is_some_and(|next| current.mime_types == next.mime_types)
                    });
                    if unchanged {
                        return Ok(());
                    }
                    clipboard.secret = secret.then(|| {
                        (
                            context.client_id,
                            source,
                            Instant::now() + SECRET_CLIPBOARD_LIFETIME,
                        )
                    });
                    clipboard.selection = selection.clone();
                    let peers = clipboard.devices.iter().copied().collect::<Vec<_>>();
                    for peer in peers {
                        clipboard.push(peer, ClipboardEvent::Selection(selection.clone()));
                    }
                    let mut now_captured = captured;
                    if !captured
                        && shell_ready
                        && let Some(mime_type) = capture_mime
                        && let Ok((reader, writer)) = crystal_sys::pipe::nonblocking_read_pipe()
                    {
                        clipboard.push(
                            context.client_id,
                            ClipboardEvent::Send {
                                source,
                                mime_type: mime_type.clone(),
                                fd: writer.into(),
                            },
                        );
                        spawn_clipboard_capture(
                            &mut clipboard,
                            ClipboardCapture {
                                reader,
                                source: (context.client_id, source),
                                mime_type,
                            },
                            context.clipboard,
                            context.bell,
                        );
                        now_captured = true;
                    }
                    if let Some(Object::DataSource { usage, .. }) = objects.get_mut(&source) {
                        *usage = DataSourceUse::Selection {
                            captured: now_captured,
                            published: true,
                        };
                    }
                    return Ok(());
                }
                clipboard.secret = secret.then(|| {
                    (
                        context.client_id,
                        source,
                        Instant::now() + SECRET_CLIPBOARD_LIFETIME,
                    )
                });
                if let Some(previous) = clipboard.selection.as_ref()
                    && previous.client != 0
                    && selection.as_ref().is_none_or(|next| {
                        next.client != previous.client || next.source != previous.source
                    })
                {
                    let previous = previous.clone();
                    clipboard.push(
                        previous.client,
                        ClipboardEvent::Cancelled {
                            source: previous.source,
                        },
                    );
                }
                clipboard.selection = selection.clone();
                let peers = clipboard.devices.iter().copied().collect::<Vec<_>>();
                for peer in peers {
                    clipboard.push(peer, ClipboardEvent::Selection(selection.clone()));
                }
                let mut did_capture = false;
                if shell_ready
                    && let Some(mime_type) = capture_mime
                    && let Ok((reader, writer)) = crystal_sys::pipe::nonblocking_read_pipe()
                {
                    clipboard.push(
                        context.client_id,
                        ClipboardEvent::Send {
                            source,
                            mime_type: mime_type.clone(),
                            fd: writer.into(),
                        },
                    );
                    spawn_clipboard_capture(
                        &mut clipboard,
                        ClipboardCapture {
                            reader,
                            source: (context.client_id, source),
                            mime_type,
                        },
                        context.clipboard,
                        context.bell,
                    );
                    did_capture = true;
                }
                if source != 0
                    && let Some(Object::DataSource { usage, .. }) = objects.get_mut(&source)
                {
                    *usage = DataSourceUse::Selection {
                        captured: did_capture,
                        published: selection.is_some(),
                    };
                }
            }
            2 => {
                objects.remove(&message.sender_id);
                context
                    .clipboard
                    .locked()
                    .devices
                    .remove(&context.client_id);
            }
            _ => return Err(protocol_error("invalid data device opcode")),
        },
        Object::DataOffer {
            version,
            source_client,
            source,
            mime_types,
            drag,
            accepted,
            source_actions,
            target_actions,
            preferred_action,
            chosen_action,
            dropped,
            left,
            finished,
            compositor_text,
            compositor_bytes,
        } => match message.opcode {
            // The drag left while these were on their way: nobody takes the
            // answer any more. Its descriptor is closed.
            0 | 1 | 3 | 4 if *left => {}
            0 => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let mime_type = reader.string()?.to_owned();
                if !mime_type.is_empty() && !mime_types.iter().any(|offered| offered == &mime_type)
                {
                    return Err(protocol_error("accepted MIME type was not offered"));
                }
                if *finished {
                    return Err(protocol_error("data offer is already finished"));
                }
                *accepted = (!mime_type.is_empty()).then_some(mime_type.clone());
                if *drag {
                    context.clipboard.locked().push(
                        *source_client,
                        ClipboardEvent::Target {
                            source: *source,
                            mime_type: accepted.clone(),
                        },
                    );
                }
            }
            1 => {
                if *finished {
                    return Err(protocol_error("data offer is already finished"));
                }
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("data offer receive is missing fd"))?;
                if !mime_types.iter().any(|offered| offered == &mime_type) {
                    return Ok(());
                }
                let held = match (compositor_bytes.as_ref(), compositor_text.as_ref()) {
                    (Some(bytes), _) => Some(Payload::Bytes(Arc::clone(bytes))),
                    (None, Some(text)) => Some(Payload::Text(Arc::clone(text))),
                    (None, None) => None,
                };
                if let Some(payload) = held {
                    clipboard_send::send(context.clipboard, context.client_id, payload, fd);
                } else if *source_client != 0 {
                    context.clipboard.locked().push(
                        *source_client,
                        ClipboardEvent::Send {
                            source: *source,
                            mime_type,
                            fd,
                        },
                    );
                }
            }
            2 => {
                if *drag && !*left && !*finished {
                    let mut clipboard = context.clipboard.locked();
                    clipboard.push(
                        *source_client,
                        ClipboardEvent::Cancelled { source: *source },
                    );
                    clipboard.drag = None;
                }
                objects.remove(&message.sender_id);
            }
            3 => {
                if *version < 3
                    || !*drag
                    || !*dropped
                    || *finished
                    || accepted.is_none()
                    || *chosen_action == 0
                {
                    return Err(protocol_error("data offer cannot be finished"));
                }
                *finished = true;
                let mut clipboard = context.clipboard.locked();
                clipboard.push(*source_client, ClipboardEvent::Finished { source: *source });
                clipboard.drag = None;
            }
            4 => {
                if *version < 3 || !*drag || *finished {
                    return Err(protocol_error("actions require an active drag offer"));
                }
                let mut reader = Reader::new(&message.body);
                let actions = reader.uint()?;
                let preferred = reader.uint()?;
                if actions & !7 != 0
                    || (preferred != 0
                        && (!preferred.is_power_of_two() || preferred & actions == 0))
                {
                    return Err(protocol_error("invalid data offer actions"));
                }
                *target_actions = actions;
                *preferred_action = preferred;
                let copy = context
                    .clipboard
                    .locked()
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.copy);
                let action = dnd_action(*source_actions, actions, preferred, copy);
                if action != *chosen_action {
                    *chosen_action = action;
                    connection.send(message.sender_id, 2, Arguments::new().uint(action))?;
                    context.clipboard.locked().push(
                        *source_client,
                        ClipboardEvent::Action {
                            source: *source,
                            action,
                        },
                    );
                }
            }
            _ => return Err(protocol_error("invalid data offer opcode")),
        },
        Object::CrystalShell { .. } => {
            let mut reader = Reader::new(&message.body);
            if context.client_id == DESKTOP_CLIENT
                && !matches!(
                    message.opcode,
                    protocol::SHELL_REQ_SET_ROLE
                        | protocol::SHELL_REQ_SET_POSITION
                        | protocol::SHELL_REQ_SET_LAYOUT_MODE
                )
            {
                return Err(protocol_error("request unavailable to desktop peer"));
            }
            if message.opcode == protocol::SHELL_REQ_SET_ROLE {
                let surface = reader.uint()?;
                let kind = match reader.uint()? {
                    0 => SurfaceKind::Wallpaper,
                    1 => SurfaceKind::Desktop,
                    2 => SurfaceKind::Panel,
                    3 => SurfaceKind::Overlay,
                    4 => SurfaceKind::Notification,
                    5 => SurfaceKind::TrayPopup,
                    _ => return Err(protocol_error("invalid shell surface role")),
                };
                if context.client_id == DESKTOP_CLIENT && kind != SurfaceKind::Desktop {
                    return Err(protocol_error(
                        "desktop peer may assign only the desktop role",
                    ));
                }
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("shell role target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Shell(kind));
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_RESERVE_EDGE {
                let edge = reader.uint()?;
                let size = reader.uint()?;
                if size > 256 {
                    return Err(protocol_error("invalid shell reserved size"));
                }
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                match edge {
                    0 => input.reserved_top = size,
                    3 => input.reserved_bottom = size,
                    _ => return Err(protocol_error("invalid shell reserved edge")),
                }
                let reserved = (input.reserved_top, input.reserved_bottom);
                input.wm.relayout_all(output, reserved, now);
                sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_POSITION {
                let surface = reader.uint()?;
                let position = (reader.int()?, reader.int()?);
                if !matches!(
                    objects.get(&surface),
                    Some(Object::Surface {
                        role: Some(SurfaceRole::Shell(_)),
                        ..
                    })
                ) {
                    return Err(protocol_error(
                        "shell position target is not a shell surface",
                    ));
                }
                context.shell_positions.insert(surface, position);
                if let Some(snapshot) = context.shared.locked().iter_mut().find(|candidate| {
                    candidate.client_id == context.client_id && candidate.surface_id == surface
                }) {
                    snapshot.x = position.0;
                    snapshot.y = position.1;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_LOGOUT {
                context.input.locked().logout_requested = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_LOCK {
                context.input.locked().lock_requested = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_OPEN_OVERVIEW {
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                if input.overview.is_some() {
                    close_view(&mut input, &mut surfaces, None, output, Instant::now());
                } else if input.wm.is_phone() {
                    open_switcher(&mut input, &surfaces, output);
                } else {
                    open_overview(&mut input, &surfaces, output, Instant::now());
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SHOW_DESKTOP {
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                input.wm.toggle_show_desktop(output, reserved, now);
                let next_focus = input.wm.focused();
                set_keyboard_focus(&mut input, next_focus);
                sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_READY {
                context.input.locked().shell_ready = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_WORKSPACE {
                let target = reader.uint()?.min(u32::from(wm::MAX_WORKSPACE)) as u8;
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                if input.wm.set_workspace(target, output, reserved, now) {
                    input.active_workspace = input.wm.active_workspace();
                    input.pointer_focus = None;
                    let next_focus = input.wm.focused();
                    set_keyboard_focus(&mut input, next_focus);
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                } else if !input.wm.is_phone() {
                    input.active_workspace = target;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_ACTIVE_PANEL {
                let panel = reader.uint()?;
                let surface = reader.uint()?;
                if panel > protocol::PANEL_MODAL {
                    return Err(protocol_error("invalid crystal_shell_v1 panel"));
                }
                if surface != 0
                    && !matches!(
                        objects.get(&surface),
                        Some(Object::Surface {
                            role: Some(SurfaceRole::Shell(_)),
                            ..
                        })
                    )
                {
                    return Err(protocol_error("keyboard panel is not a shell surface"));
                }
                let mut input = context.input.locked();
                input.active_panel = (panel != protocol::PANEL_CLOSE).then_some(panel);
                let grab = (surface != 0 && input.active_panel.is_some())
                    .then_some((context.client_id, surface));
                set_keyboard_grab(&mut input, grab);
                if input.active_panel.is_none() {
                    input.pointer_focus = None;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_PASTE {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let text = {
                    let mut clipboard = context.clipboard.locked();
                    let found = clipboard.history.iter().position(|e| e.id == entry_id);
                    if let Some(pos) = found {
                        let entry = clipboard.history.remove(pos);
                        let text = Arc::clone(&entry.text);
                        clipboard.set_compositor_entry(&entry);
                        clipboard.history.insert(0, entry);
                        clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                        Some(text)
                    } else {
                        None
                    }
                };
                if text.is_some() {
                    let surfaces = context.shared.locked();
                    let mut input = context.input.locked();
                    input.active_panel = None;
                    input.pointer_focus = None;
                    set_keyboard_grab(&mut input, None);
                    if let Some((target_client, target_surface)) = input.keyboard_focus {
                        let terminal = surfaces
                            .iter()
                            .find(|s| {
                                s.client_id == target_client && s.surface_id == target_surface
                            })
                            .is_some_and(|s| is_terminal_app_id(&s.app_id));
                        let locked = input.locked_modifiers;
                        let depressed = if terminal {
                            (1 << 2) | (1 << 0) // Ctrl + Shift
                        } else {
                            1 << 2 // Ctrl
                        };
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Modifiers {
                                depressed,
                                latched: 0,
                                locked,
                                group: 0,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Key {
                                key: 47,
                                pressed: true,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Key {
                                key: 47,
                                pressed: false,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Modifiers {
                                depressed: 0,
                                latched: 0,
                                locked,
                                group: 0,
                            },
                        );
                    }
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_PIN {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let pinned = reader.uint()? != 0;
                let mut clipboard = context.clipboard.locked();
                if let Some(entry) = clipboard.history.iter_mut().find(|e| e.id == entry_id) {
                    entry.pinned = pinned;
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_DELETE {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let mut clipboard = context.clipboard.locked();
                let before = clipboard.history.len();
                clipboard.history.retain(|e| e.id != entry_id);
                if clipboard.history.len() != before {
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_CLEAR {
                let mut clipboard = context.clipboard.locked();
                let before = clipboard.history.len();
                clipboard.history.retain(|e| e.pinned);
                if clipboard.history.len() != before {
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_LAYOUT_MODE {
                let Some(mode) = LayoutMode::from_u32(reader.uint()?) else {
                    return Err(protocol_error("invalid crystal_shell_v1 layout mode"));
                };
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                if input.wm.set_layout_mode(mode, output, reserved, now) {
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_PORTAL_INHIBIT {
                let inhibited = reader.uint()? != 0;
                context.input.locked().portal_inhibited = inhibited;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_LOCK_INFO {
                let media = reader.string()?.chars().take(256).collect();
                let lines = reader.string()?.chars().take(1024).collect();
                context.input.locked().lock_info = Some((media, lines));
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_REGISTER_SHORTCUT {
                let shortcut_id = reader.uint()?;
                let mods = reader.uint()?;
                let key = reader.uint()?;
                let mut input = context.input.locked();
                input
                    .portal_shortcuts
                    .retain(|&(id, _, _)| id != shortcut_id);
                if input.portal_shortcuts.len() < 128 {
                    input.portal_shortcuts.push((shortcut_id, mods, key));
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_UNREGISTER_SHORTCUT {
                let shortcut_id = reader.uint()?;
                let mut input = context.input.locked();
                input
                    .portal_shortcuts
                    .retain(|&(id, _, _)| id != shortcut_id);
                input.active_portal_shortcuts.remove(&shortcut_id);
                return Ok(());
            }
            let client = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
            let surface = reader.uint()?;
            let output = unpack_size(context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = context.shared.locked();
            let Some(index) = surfaces
                .iter()
                .position(|window| window.client_id == client && window.surface_id == surface)
            else {
                return Err(protocol_error("shell action targets an unknown window"));
            };
            let mut input = context.input.locked();
            sync_surfaces_into_wm(&mut input, &surfaces);
            let reserved = (input.reserved_top, input.reserved_bottom);
            let id = (client, surface);
            match message.opcode {
                protocol::SHELL_REQ_ACTIVATE => {
                    input.switcher = None;
                    let was_minimized = surfaces[index].minimized;
                    surfaces[index].minimized = false;
                    if let Some(w) = input.wm.window_mut(id) {
                        w.minimized = false;
                    }
                    let ws = surfaces[index].workspace;
                    let switched = input.wm.set_workspace(ws, output, reserved, now);
                    input.active_workspace = input.wm.active_workspace();
                    if was_minimized && !switched {
                        input.wm.relayout_workspace(ws, output, reserved, now, true);
                    }
                    input.wm.set_focused(Some(id));
                    let window = surfaces.remove(index);
                    surfaces.push(window);
                    set_keyboard_focus(&mut input, Some(id));
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                protocol::SHELL_REQ_MINIMIZE => {
                    surfaces[index].minimized = true;
                    if let Some(w) = input.wm.window_mut(id) {
                        w.minimized = true;
                    }
                    let ws = surfaces[index].workspace;
                    let active_ws = input.active_workspace;
                    input
                        .wm
                        .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                    if input.keyboard_focus == Some(id) {
                        let next = input.wm.top_window(input.active_workspace);
                        input.wm.set_focused(next);
                        set_keyboard_focus(&mut input, next);
                    }
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                protocol::SHELL_REQ_CLOSE => {
                    queue_input(&mut input, client, RoutedInput::Close { surface });
                }
                protocol::SHELL_REQ_MOVE_TO_WORKSPACE => {
                    let target = reader.uint()?.min(u32::from(wm::MAX_WORKSPACE)) as u8;
                    if input
                        .wm
                        .move_to_workspace(id, target, output, reserved, now)
                    {
                        surfaces[index].workspace = target;
                        if input.keyboard_focus == Some(id) && target != input.active_workspace {
                            let next = input.wm.focused();
                            set_keyboard_focus(&mut input, next);
                        }
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_MAXIMIZED | protocol::SHELL_REQ_SET_FULLSCREEN => {
                    let value = reader.uint()? != 0;
                    if message.opcode == protocol::SHELL_REQ_SET_MAXIMIZED {
                        if input.wm.is_phone() {
                            return Ok(());
                        }
                        surfaces[index].maximized = value;
                        if let Some(w) = input.wm.window_mut(id) {
                            w.maximized = value;
                        }
                    } else {
                        surfaces[index].fullscreen = value;
                        if let Some(w) = input.wm.window_mut(id) {
                            w.fullscreen = value;
                        }
                    }
                    input.wm.relayout_workspace(
                        surfaces[index].workspace,
                        output,
                        reserved,
                        now,
                        false,
                    );
                    queue_input(
                        &mut input,
                        client,
                        RoutedInput::WindowState {
                            surface,
                            maximized: (message.opcode == protocol::SHELL_REQ_SET_MAXIMIZED)
                                .then_some(value),
                            fullscreen: (message.opcode == protocol::SHELL_REQ_SET_FULLSCREEN)
                                .then_some(value),
                        },
                    );
                }
                protocol::SHELL_REQ_SET_FLOATING => {
                    let value = reader.uint()? != 0;
                    if input
                        .wm
                        .set_window_floating(id, value, output, reserved, now)
                    {
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_ALWAYS_ON_TOP => {
                    let value = reader.uint()? != 0;
                    if input.wm.set_always_on_top(id, value) {
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_PIP => {
                    let value = reader.uint()? != 0;
                    if input.wm.set_pip(id, value, output, reserved, now) {
                        let max_state = input.wm.window(id).map(|w| w.maximized);
                        if let Some(max) = max_state {
                            queue_input(
                                &mut input,
                                client,
                                RoutedInput::WindowState {
                                    surface,
                                    maximized: Some(max),
                                    fullscreen: Some(false),
                                },
                            );
                        }
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SNAP_WINDOW => {
                    let zone = reader.uint()?;
                    if let Some(target) = SnapTarget::from_u32(zone) {
                        if input.wm.is_window_tiled(id) {
                            let _ = input
                                .wm
                                .set_window_floating(id, true, output, reserved, now);
                        }
                        if input.wm.snap_window(id, target, output, reserved, now) {
                            let max_state = input.wm.window(id).map(|w| w.maximized);
                            if let Some(max) = max_state {
                                queue_input(
                                    &mut input,
                                    client,
                                    RoutedInput::WindowState {
                                        surface,
                                        maximized: Some(max),
                                        fullscreen: None,
                                    },
                                );
                            }
                            sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                        }
                    }
                }
                _ => return Err(protocol_error("unsupported crystal_shell_v1 request")),
            }
        }
        Object::CrystalTheme { .. } => match message.opcode {
            protocol::THEME_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_theme_v1 opcode")),
        },
        Object::CrystalCapture => match message.opcode {
            capture_wire::REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            capture_wire::REQ_CAPTURE => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let flags = reader.uint()?;
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("capture is missing its fd"))?;
                let mut input = context.input.locked();
                if input.capture_requests.len() < 4 {
                    input.capture_requests.push_back(CaptureRequest {
                        client: context.client_id,
                        id,
                        flags,
                        fd,
                    });
                } else {
                    input
                        .capture_results
                        .push_back((context.client_id, id, 0, 0, 1));
                }
            }
            capture_wire::REQ_LIST_WINDOWS => {
                let windows: Vec<(i32, i32, u32, u32, String)> = {
                    let surfaces = context.shared.locked();
                    let workspace = context.input.locked().active_workspace;
                    surfaces
                        .iter()
                        .filter(|s| {
                            s.kind == SurfaceKind::Application
                                && !s.minimized
                                && s.workspace == workspace
                                && s.width > 0
                                && s.height > 0
                        })
                        .take(64)
                        .map(|s| (s.x, s.y, s.width, s.height, s.title.clone()))
                        .collect()
                };
                let scale = context.output_scale_120.load(Ordering::Acquire);
                for (x, y, width, height, title) in windows {
                    connection.send(
                        message.sender_id,
                        capture_wire::EVT_WINDOW,
                        Arguments::new()
                            .int(x)
                            .int(y)
                            .uint(width)
                            .uint(height)
                            .string(truncate_utf8(&title, 256)),
                    )?;
                }
                connection.send(
                    message.sender_id,
                    capture_wire::EVT_WINDOWS_DONE,
                    Arguments::new().uint(scale),
                )?;
            }
            _ => return Err(protocol_error("invalid crystal_capture_v1 opcode")),
        },
        Object::CrystalGlass => match message.opcode {
            protocol::GLASS_REQ_SET_REGIONS => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let raw = reader.array()?;
                let regions = GlassRegion::decode_slice(raw)
                    .ok_or_else(|| protocol_error("invalid crystal_glass_v1 region array"))?;
                let Some(Object::Surface {
                    glass_regions,
                    glass_dirty,
                    ..
                }) = objects.get_mut(&surface)
                else {
                    return Err(protocol_error("glass region target is not a surface"));
                };
                *glass_regions = regions;
                *glass_dirty = true;
            }
            protocol::GLASS_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_glass_v1 opcode")),
        },
        Object::LinuxDmabuf { .. }
        | Object::DmabufParams { .. }
        | Object::DmabufFeedback { .. }
        | Object::DmabufBuffer(_) => dispatch_dmabuf(connection, objects, message, context)?,
        Object::ColorManager { .. }
        | Object::ColorOutput { .. }
        | Object::ColorSurface { .. }
        | Object::ColorFeedback { .. }
        | Object::ColorParams(_)
        | Object::ImageDescription { .. } => {
            color_management::dispatch(connection, objects, &message, context)?;
        }
        Object::TextInputManager { .. }
        | Object::TextInput(_)
        | Object::InputMethodManager
        | Object::InputMethod(_)
        | Object::InputPopup { .. }
        | Object::InputMethodGrab { .. }
        | Object::VirtualKeyboardManager
        | Object::VirtualKeyboard { .. } => {
            input_method::dispatch(connection, objects, message, context)?;
        }
        Object::FractionalScaleManager
        | Object::FractionalScale { .. }
        | Object::SinglePixelBufferManager
        | Object::CursorShapeManager { .. }
        | Object::CursorShapeDevice { .. }
        | Object::XdgActivation
        | Object::XdgActivationToken { .. }
        | Object::PrimarySelectionManager
        | Object::PrimarySelectionSource { .. }
        | Object::PrimarySelectionDevice
        | Object::PrimarySelectionOffer { .. }
        | Object::IdleInhibitManager
        | Object::IdleInhibitor { .. }
        | Object::RelativePointerManager
        | Object::RelativePointer
        | Object::PointerConstraints
        | Object::LockedPointer { .. }
        | Object::ConfinedPointer { .. }
        | Object::KeyboardShortcutsInhibitManager
        | Object::KeyboardShortcutsInhibitor { .. }
        | Object::LinuxDrmSyncobjManager
        | Object::SyncobjSurface { .. }
        | Object::SyncobjTimeline(_)
        | Object::SecurityContextManager
        | Object::SecurityContext { .. } => {
            dispatch_extension(connection, objects, message, context)?;
        }
    }
    // Wayland requires wl_display.delete_id for every client-allocated object
    // ID destroyed by a client request so libwayland-client can recycle IDs.
    if sender_id < 0xff00_0000 && !objects.contains_key(&sender_id) {
        connection.unregister_interface(sender_id);
        connection.send(1, 1, Arguments::new().uint(sender_id))?;
    }
    Ok(())
}

/// Ends `popup`'s grab when its object goes; popups grabbed above it are
/// dismissed, and the keyboard returns to what is below.
/// How long an `xdg_activation_v1` token stays good.
const ACTIVATION_TOKEN_LIFETIME: Duration = Duration::from_secs(30);
const MAX_ACTIVATION_TOKENS: usize = 64;
/// Windows marked as wanting the focus at once.
const MAX_ATTENTION: usize = 64;

/// A fresh `xdg_activation_v1` token: 128 random bits, so no client can
/// guess another's. `None` without randomness.
pub(super) fn activation_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    crystal_sys::random::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(super) fn release_popup_grab(context: &mut ClientContext<'_>, popup: u32) {
    let mut hub = context.input.locked();
    let client = context.client_id;
    let Some(index) = hub
        .popup_grabs
        .iter()
        .position(|&(c, grabbed, _)| c == client && grabbed == popup)
    else {
        return;
    };
    let above = hub.popup_grabs.split_off(index);
    for &(_, dismissed, _) in above.iter().skip(1).rev() {
        queue_input(
            &mut hub,
            client,
            RoutedInput::PopupDone { popup: dismissed },
        );
    }
    let had_keyboard = above
        .iter()
        .any(|&(_, _, surface)| hub.keyboard_focus == Some((client, surface)));
    if had_keyboard {
        let next = popup_focus(&hub, hub.wm.focused());
        set_keyboard_focus(&mut hub, next);
    }
}

/// Ends a decoration `configure` with `xdg_surface.configure`, which the
/// client acks before the new mode applies. Before the first configure
/// the initial one does that.
fn end_decoration_configure(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    toplevel: u32,
) -> io::Result<()> {
    let Some(&Object::XdgToplevel { xdg_surface, .. }) = objects.get(&toplevel) else {
        return Ok(());
    };
    if context.initial_configures.contains_key(&xdg_surface) {
        return Ok(());
    }
    let serial = next_serial(context);
    if let Some(Object::XdgSurface {
        configure_serial,
        acked,
        ..
    }) = objects.get_mut(&xdg_surface)
    {
        *configure_serial = Some(serial);
        *acked = false;
    }
    connection.send(xdg_surface, 0, Arguments::new().uint(serial))
}

/// `wl_seat.capabilities`: pointer and keyboard, and touch while a
/// touchscreen is attached.
pub(super) fn seat_capabilities(context: &ClientContext<'_>) -> u32 {
    const POINTER_AND_KEYBOARD: u32 = 1 | 2;
    const TOUCH: u32 = 4;
    if context.input.locked().touch_available {
        POINTER_AND_KEYBOARD | TOUCH
    } else {
        POINTER_AND_KEYBOARD
    }
}

/// A blur region as glass: plain frame glass behind each rectangle, or
/// behind their bounding box when there are more than glass allows.
fn blur_regions(rectangles: &[RegionRect]) -> Vec<GlassRegion> {
    let glass = |(x, y, width, height): RegionRect| GlassRegion {
        rect: Rect {
            x,
            y,
            width,
            height,
        },
        radius: 0,
        kind: crystal_renderer::GlassKind::Frame,
    };
    let rectangles: Vec<RegionRect> = rectangles
        .iter()
        .copied()
        .filter(|&(_, _, width, height)| width > 0 && height > 0)
        .collect();
    if rectangles.len() <= crystal_renderer::MAX_GLASS_REGIONS {
        return rectangles.into_iter().map(glass).collect();
    }
    let left = rectangles.iter().map(|r| r.0).min().unwrap_or(0);
    let top = rectangles.iter().map(|r| r.1).min().unwrap_or(0);
    let right = rectangles
        .iter()
        .map(|r| i64::from(r.0) + i64::from(r.2))
        .max()
        .unwrap_or(0);
    let bottom = rectangles
        .iter()
        .map(|r| i64::from(r.1) + i64::from(r.3))
        .max()
        .unwrap_or(0);
    vec![glass((
        left,
        top,
        (right - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32,
        (bottom - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32,
    ))]
}

/// Most rectangles one `wl_region` keeps before it becomes its bounding box.
const MAX_REGION_RECTANGLES: usize = 256;

type RegionRect = (i32, i32, u32, u32);

/// `rectangles` minus `cut`: each rectangle is split into the parts
/// above, below, left, and right of the cut.
pub(super) fn subtract_rectangle(rectangles: &[RegionRect], cut: RegionRect) -> Vec<RegionRect> {
    let edges = |(x, y, w, h): RegionRect| {
        (
            i64::from(x),
            i64::from(y),
            i64::from(x) + i64::from(w),
            i64::from(y) + i64::from(h),
        )
    };
    let (cx0, cy0, cx1, cy1) = edges(cut);
    let mut out = Vec::with_capacity(rectangles.len());
    for &rectangle in rectangles {
        let (x0, y0, x1, y1) = edges(rectangle);
        if x1 <= cx0 || cx1 <= x0 || y1 <= cy0 || cy1 <= y0 {
            out.push(rectangle);
            continue;
        }
        let mut piece = |left: i64, top: i64, right: i64, bottom: i64| {
            if right > left && bottom > top {
                out.push((
                    left as i32,
                    top as i32,
                    (right - left) as u32,
                    (bottom - top) as u32,
                ));
            }
        };
        let (my0, my1) = (y0.max(cy0), y1.min(cy1));
        piece(x0, y0, x1, my0);
        piece(x0, my1, x1, y1);
        piece(x0, my0, x0.max(cx0), my1);
        piece(x1.min(cx1), my0, x1, my1);
    }
    out
}

/// The smallest rectangle around all of `rectangles`.
fn bounding_box(rectangles: &[RegionRect]) -> RegionRect {
    let mut bounds: Option<(i64, i64, i64, i64)> = None;
    for &(x, y, w, h) in rectangles {
        let (x0, y0) = (i64::from(x), i64::from(y));
        let (x1, y1) = (x0 + i64::from(w), y0 + i64::from(h));
        bounds = Some(bounds.map_or((x0, y0, x1, y1), |(a, b, c, d)| {
            (a.min(x0), b.min(y0), c.max(x1), d.max(y1))
        }));
    }
    let (x0, y0, x1, y1) = bounds.unwrap_or_default();
    let clamp = |value: i64| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let (left, top) = (clamp(x0), clamp(y0));
    (
        left,
        top,
        (x1 - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32,
        (y1 - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32,
    )
}

/// Adds `offset` to the surface's pending `wl_surface.attach`/`offset` move.
fn add_pending_offset(context: &mut ClientContext<'_>, surface: u32, offset: (i32, i32)) {
    let pending = context.pending_offsets.entry(surface).or_default();
    pending.0 = pending.0.saturating_add(offset.0);
    pending.1 = pending.1.saturating_add(offset.1);
}

fn cursor_shape_from_protocol(shape: u32) -> CursorShape {
    match shape {
        // e_resize, w_resize, ew_resize, col_resize
        18 | 25 | 26 | 30 => CursorShape::ResizeHorizontal,
        // n_resize, s_resize, ns_resize, row_resize
        19 | 22 | 27 | 31 => CursorShape::ResizeVertical,
        // nw_resize, se_resize, nwse_resize
        21 | 23 | 29 => CursorShape::ResizeDiagonalDown,
        // ne_resize, sw_resize, nesw_resize
        20 | 24 | 28 => CursorShape::ResizeDiagonalUp,
        _ => CursorShape::Arrow,
    }
}

fn dispatch_extension(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        // wp_fractional_scale_manager_v1
        (Some(Object::FractionalScaleManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::FractionalScaleManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("fractional scale target is not a surface"));
            }
            if objects.values().any(|obj| {
                matches!(obj, Object::FractionalScale { surface: existing } if *existing == surface)
            }) {
                return Err(protocol_error("surface already has a fractional scale"));
            }
            objects.insert(new_id, Object::FractionalScale { surface });
            connection.register_interface(new_id, "wp_fractional_scale_v1");
            // Denominator is 120 per wp_fractional_scale_v1 spec (120 = 1.0x).
            let scale_120 = context.output_scale_120.load(Ordering::Acquire);
            connection.send(new_id, 0, Arguments::new().uint(scale_120))?;
        }
        (Some(Object::FractionalScale { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // wp_single_pixel_buffer_manager_v1
        (Some(Object::SinglePixelBufferManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SinglePixelBufferManager), 1) => {
            let new_id = reader.uint()?;
            let r = reader.uint()?;
            let g = reader.uint()?;
            let b = reader.uint()?;
            let a = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let a8 = a >> 24;
            let r8 = r >> 24;
            let g8 = g >> 24;
            let b8 = b >> 24;
            let pixel = (a8 << 24) | (r8 << 16) | (g8 << 8) | b8;
            objects.insert(
                new_id,
                Object::SinglePixelBuffer {
                    pixel,
                    argb: a8 < 255,
                },
            );
            connection.register_interface(new_id, "wl_buffer");
        }

        // wp_cursor_shape_manager_v1 & wp_cursor_shape_device_v1
        (Some(Object::CursorShapeManager { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::CursorShapeManager { version }), 1) => {
            let version = *version;
            let new_id = reader.uint()?;
            let pointer = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error("cursor shape target is not a wl_pointer"));
            }
            objects.insert(new_id, Object::CursorShapeDevice { version });
            connection.register_interface(new_id, "wp_cursor_shape_device_v1");
        }
        (Some(Object::CursorShapeManager { version }), 2) => {
            // get_tablet_tool_v2: no tablet tool exists, create an inert device.
            let version = *version;
            let new_id = reader.uint()?;
            let _tablet_tool = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(new_id, Object::CursorShapeDevice { version });
            connection.register_interface(new_id, "wp_cursor_shape_device_v1");
        }
        (Some(Object::CursorShapeDevice { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::CursorShapeDevice { version }), 1) => {
            let max_shape = if *version >= 2 { 36 } else { 34 };
            let _serial = reader.uint()?;
            let shape = reader.uint()?;
            if !(1..=max_shape).contains(&shape) {
                return Err(protocol_error("invalid cursor shape"));
            }
            let mapped = cursor_shape_from_protocol(shape);
            let mut hub = context.input.locked();
            if hub
                .pointer_focus
                .is_some_and(|(focus_client, _)| focus_client == context.client_id)
            {
                hub.client_cursor_shape = Some((context.client_id, mapped));
                hub.cursor_surface = None;
                hub.client_cursor = None;
            }
        }

        // xdg_activation_v1 & xdg_activation_token_v1
        (Some(Object::XdgActivation), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::XdgActivation), 1) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(
                new_id,
                Object::XdgActivationToken {
                    committed: false,
                    app_id: None,
                    surface: None,
                    serial: None,
                },
            );
            connection.register_interface(new_id, "xdg_activation_token_v1");
        }
        (Some(Object::XdgActivation), 2) => {
            let token = reader.string()?.to_owned();
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("activation target is not a wl_surface"));
            }
            let output = unpack_size(context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = context.shared.locked();
            let mut hub = context.input.locked();
            let target = (context.client_id, surface);
            let issued = hub.activation_tokens.remove(&token);
            if hub.wm.window(target).is_none() {
                return Ok(());
            }
            if issued.is_none_or(|at| at.elapsed() > ACTIVATION_TOKEN_LIFETIME) {
                // Without the user's say-so the window may not take the
                // focus; the taskbar shows that it wants it.
                if hub.keyboard_focus != Some(target)
                    && hub.attention.len() < MAX_ATTENTION
                    && hub.attention.insert(target)
                {
                    drop(hub);
                    drop(surfaces);
                    context.bell.ring(super::SHELL_CLIENT);
                }
                return Ok(());
            }
            let reserved = (hub.reserved_top, hub.reserved_bottom);
            if let Some(w) = hub.wm.window_mut(target) {
                w.minimized = false;
                let ws = w.workspace;
                if ws != hub.active_workspace {
                    hub.wm.set_workspace(ws, output, reserved, now);
                    hub.active_workspace = hub.wm.active_workspace();
                }
            }
            if let Some(snapshot) = surfaces
                .iter_mut()
                .find(|s| s.client_id == target.0 && s.surface_id == target.1)
            {
                snapshot.minimized = false;
            }
            hub.wm.set_focused(Some(target));
            set_keyboard_focus(&mut hub, Some(target));
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
        }
        (Some(Object::XdgActivationToken { .. }), 0) => {
            let serial = reader.uint()?;
            let seat = reader.uint()?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("activation token seat is invalid"));
            }
            if let Some(Object::XdgActivationToken {
                committed,
                serial: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *slot = Some(serial);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 1) => {
            let app_id = reader.string()?.to_owned();
            if let Some(Object::XdgActivationToken {
                committed,
                app_id: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *slot = Some(app_id);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 2) => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("activation token surface is invalid"));
            }
            if let Some(Object::XdgActivationToken {
                committed,
                surface: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *slot = Some(surface);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 3) => {
            if let Some(Object::XdgActivationToken { committed, .. }) = objects.get_mut(&id) {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *committed = true;
            }
            let (serial, _surface) = match objects.get(&id) {
                Some(&Object::XdgActivationToken {
                    serial, surface, ..
                }) => (serial, surface),
                _ => (None, None),
            };
            let issued = activation_token();
            let mut hub = context.input.locked();
            // The shell launches and raises apps for the user. Anyone else
            // names the input that asked for it, and must have the keyboard.
            let trusted = context.client_id == super::SHELL_CLIENT
                || (serial.is_some()
                    && (serial == context.last_pointer_button_serial
                        || serial == context.last_key_serial)
                    && hub
                        .keyboard_focus
                        .is_some_and(|(client, _)| client == context.client_id));
            // Without randomness the client still gets an answer: a token
            // that activates nothing.
            let token = issued.clone().unwrap_or_else(|| String::from("-"));
            if trusted && let Some(token) = issued {
                if hub.activation_tokens.len() >= MAX_ACTIVATION_TOKENS
                    && let Some(oldest) = hub
                        .activation_tokens
                        .iter()
                        .min_by_key(|(_, at)| **at)
                        .map(|(token, _)| token.clone())
                {
                    hub.activation_tokens.remove(&oldest);
                }
                hub.activation_tokens.insert(token, Instant::now());
            }
            drop(hub);
            connection.send(id, 0, Arguments::new().string(&token))?;
        }
        (Some(Object::XdgActivationToken { .. }), 4) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // zwp_primary_selection_device_manager_v1 & friends
        (Some(Object::PrimarySelectionManager), 0) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(
                new_id,
                Object::PrimarySelectionSource {
                    mime_types: Vec::new(),
                    usage: PrimarySourceUse::Unused,
                },
            );
            connection.register_interface(new_id, "zwp_primary_selection_source_v1");
        }
        (Some(Object::PrimarySelectionManager), 1) => {
            let new_id = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("primary selection seat is invalid"));
            }
            objects.insert(new_id, Object::PrimarySelectionDevice);
            connection.register_interface(new_id, "zwp_primary_selection_device_v1");
            let focused = {
                let hub = context.input.locked();
                hub.keyboard_grab
                    .or(hub.keyboard_focus)
                    .is_some_and(|(client, _)| client == context.client_id)
            };
            let mut clipboard = context.clipboard.locked();
            clipboard.primary_devices.insert(context.client_id);
            if focused && clipboard.primary_selection.is_some() {
                let selection = clipboard.primary_selection.clone();
                clipboard.push(
                    context.client_id,
                    ClipboardEvent::PrimarySelection(selection),
                );
            }
        }
        (Some(Object::PrimarySelectionManager), 2) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::PrimarySelectionSource { .. }), 0) => {
            let mime_type = reader.string()?.to_owned();
            if let Some(Object::PrimarySelectionSource { mime_types, .. }) = objects.get_mut(&id) {
                if mime_type.is_empty() || mime_type.len() > 256 {
                    return Err(protocol_error("invalid primary selection MIME type"));
                }
                if !mime_types.iter().any(|existing| existing == &mime_type) {
                    if mime_types.len() >= 64 {
                        return Err(protocol_error("invalid primary selection MIME type"));
                    }
                    mime_types.push(mime_type);
                }
            }
        }
        (Some(Object::PrimarySelectionSource { .. }), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            let mut clipboard = context.clipboard.locked();
            clipboard.clear_primary_selection(context.client_id, Some(id));
        }
        (Some(Object::PrimarySelectionDevice), 0) => {
            let source = reader.uint()?;
            let _serial = reader.uint()?;
            let (selection, previous_usage) = if source == 0 {
                (None, PrimarySourceUse::Unused)
            } else {
                let Some(Object::PrimarySelectionSource { mime_types, usage }) =
                    objects.get(&source)
                else {
                    return Err(protocol_error("primary selection source is invalid"));
                };
                let previous_usage = *usage;
                if mime_types.is_empty() {
                    (None, previous_usage)
                } else {
                    (
                        Some(SelectionDescriptor {
                            client: context.client_id,
                            source,
                            mime_types: mime_types.clone(),
                            actions: 0,
                            compositor_text: None,
                            compositor_bytes: None,
                        }),
                        previous_usage,
                    )
                }
            };
            // Lock order is input, then clipboard (pointer motion holds
            // input while it routes drags). Input stays held until the
            // clipboard is: focus cannot move between reading it and
            // publishing, so a newly focused client never reads the old
            // selection while the offer goes to the one that left.
            let hub = context.input.locked();
            let focused_client = hub
                .keyboard_grab
                .or(hub.keyboard_focus)
                .map(|(client, _)| client);
            let mut clipboard = context.clipboard.locked();
            drop(hub);
            if matches!(
                previous_usage,
                PrimarySourceUse::Selection { published: true }
            ) {
                let is_current = clipboard.primary_selection.as_ref().is_some_and(|current| {
                    current.client == context.client_id && current.source == source
                });
                if !is_current {
                    return Ok(());
                }
                let unchanged = clipboard.primary_selection.as_ref().is_some_and(|current| {
                    selection
                        .as_ref()
                        .is_some_and(|next| current.mime_types == next.mime_types)
                });
                if unchanged {
                    return Ok(());
                }
                clipboard.primary_selection = selection.clone();
                if let Some(peer) = focused_client
                    && clipboard.primary_devices.contains(&peer)
                {
                    clipboard.push(peer, ClipboardEvent::PrimarySelection(selection));
                }
                return Ok(());
            }
            if let Some(previous) = clipboard.primary_selection.as_ref()
                && selection.as_ref().is_none_or(|next| {
                    next.client != previous.client || next.source != previous.source
                })
            {
                let previous = previous.clone();
                clipboard.push(
                    previous.client,
                    ClipboardEvent::PrimaryCancelled {
                        source: previous.source,
                    },
                );
            }
            clipboard.primary_selection = selection.clone();
            if let Some(peer) = focused_client
                && clipboard.primary_devices.contains(&peer)
            {
                clipboard.push(peer, ClipboardEvent::PrimarySelection(selection.clone()));
            }
            if source != 0
                && let Some(Object::PrimarySelectionSource { usage, .. }) = objects.get_mut(&source)
            {
                *usage = PrimarySourceUse::Selection {
                    published: selection.is_some(),
                };
            }
        }
        (Some(Object::PrimarySelectionDevice), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            if !objects
                .values()
                .any(|obj| matches!(obj, Object::PrimarySelectionDevice))
            {
                context
                    .clipboard
                    .locked()
                    .primary_devices
                    .remove(&context.client_id);
            }
        }
        (Some(Object::PrimarySelectionOffer { .. }), 0) => {
            let mime_type = reader.string()?.to_owned();
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("primary selection receive missing fd"))?;
            if let Some(Object::PrimarySelectionOffer {
                source_client,
                source,
                mime_types,
            }) = objects.get(&id)
                && mime_types.iter().any(|existing| existing == &mime_type)
            {
                let mut clipboard = context.clipboard.locked();
                clipboard.push(
                    *source_client,
                    ClipboardEvent::PrimarySend {
                        source: *source,
                        mime_type,
                        fd,
                    },
                );
            }
        }
        (Some(Object::PrimarySelectionOffer { .. }), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // wp_security_context_manager_v1 & wp_security_context_v1
        (Some(Object::SecurityContextManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SecurityContextManager), 1) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if message.fds.len() < 2 {
                return Err(protocol_error(
                    "wp_security_context_manager_v1.create_listener requires listen_fd and close_fd",
                ));
            }
            let listen_fd = message.fds.remove(0);
            let close_fd = message.fds.remove(0);
            objects.insert(
                new_id,
                Object::SecurityContext {
                    listen_fd: Some(listen_fd),
                    close_fd: Some(close_fd),
                    context: SecurityContext::default(),
                    committed: false,
                },
            );
            connection.register_interface(new_id, "wp_security_context_v1");
        }
        (Some(Object::SecurityContext { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SecurityContext { .. }), 1..=3) => {
            let value = reader.string()?.to_owned();
            if let Some(Object::SecurityContext {
                context: sec,
                committed,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("wp_security_context_v1 already committed"));
                }
                let slot = match message.opcode {
                    1 => &mut sec.sandbox_engine,
                    2 => &mut sec.app_id,
                    _ => &mut sec.instance_id,
                };
                if slot.is_some() {
                    return Err(protocol_error(
                        "wp_security_context_v1 metadata already set",
                    ));
                }
                *slot = Some(value);
            }
        }
        (Some(Object::SecurityContext { .. }), 4) => {
            let (listen_fd, close_fd, sec_ctx) = if let Some(Object::SecurityContext {
                listen_fd,
                close_fd,
                context: sec,
                committed,
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("wp_security_context_v1 already committed"));
                }
                *committed = true;
                (
                    listen_fd
                        .take()
                        .ok_or_else(|| protocol_error("missing listen_fd"))?,
                    close_fd
                        .take()
                        .ok_or_else(|| protocol_error("missing close_fd"))?,
                    sec.clone(),
                )
            } else {
                return Err(protocol_error("missing security context object"));
            };
            let listener = crystal_sys::net::listener_from_fd(listen_fd)
                .map_err(|e| protocol_error(&format!("invalid listen_fd: {e}")))?;
            let shared_state = context
                .shared_state
                .clone()
                .ok_or_else(|| protocol_error("security context listener unavailable"))?;
            std::thread::Builder::new()
                .name("crystal-sec-ctx".into())
                .spawn(move || {
                    run_security_context_listener(listener, close_fd, sec_ctx, shared_state);
                })
                .map_err(|e| protocol_error(&format!("cannot spawn security listener: {e}")))?;
        }

        // zwp_idle_inhibit_manager_v1 & zwp_idle_inhibitor_v1
        (Some(Object::IdleInhibitManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::IdleInhibitManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("idle inhibitor target is not a surface"));
            }
            objects.insert(new_id, Object::IdleInhibitor { _surface: surface });
            connection.register_interface(new_id, "zwp_idle_inhibitor_v1");
            context
                .input
                .locked()
                .idle_inhibitors
                .push((context.client_id, new_id, surface));
        }
        (Some(Object::IdleInhibitor { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            context
                .input
                .locked()
                .idle_inhibitors
                .retain(|&(c, obj, _)| !(c == context.client_id && obj == id));
        }

        // zwp_relative_pointer_manager_v1 & zwp_relative_pointer_v1
        (Some(Object::RelativePointerManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::RelativePointerManager), 1) => {
            let new_id = reader.uint()?;
            let pointer = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error(
                    "relative pointer target is not a wl_pointer",
                ));
            }
            objects.insert(new_id, Object::RelativePointer);
            connection.register_interface(new_id, "zwp_relative_pointer_v1");
        }
        (Some(Object::RelativePointer), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // zwp_pointer_constraints_v1 & locked/confined pointer
        (Some(Object::PointerConstraints), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::PointerConstraints), 1 | 2) => {
            let is_lock = message.opcode == 1;
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            let pointer = reader.uint()?;
            let region = reader.uint()?;
            let lifetime = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("pointer constraint target is not a surface"));
            }
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error("pointer constraint pointer is invalid"));
            }
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("pointer constraint region is invalid"));
            }
            if lifetime != super::ONESHOT && lifetime != super::PERSISTENT {
                return Err(protocol_error("invalid pointer constraint lifetime"));
            }
            let already = objects.values().any(|obj| {
                matches!(
                    obj,
                    Object::LockedPointer { surface: s, .. }
                        | Object::ConfinedPointer { surface: s, .. }
                        if *s == surface
                )
            });
            if already {
                return Err(protocol_error("surface already has a pointer constraint"));
            }
            let region = super::constraints::region_of(objects, region);
            let pending = super::constraints::ConstraintChange::default();
            let object = if is_lock {
                connection.register_interface(new_id, "zwp_locked_pointer_v1");
                Object::LockedPointer {
                    surface,
                    lifetime,
                    active: false,
                    region,
                    hint: None,
                    pending,
                }
            } else {
                connection.register_interface(new_id, "zwp_confined_pointer_v1");
                Object::ConfinedPointer {
                    surface,
                    lifetime,
                    active: false,
                    region,
                    hint: None,
                    pending,
                }
            };
            objects.insert(new_id, object);
            // Active at once when the pointer is already in its region.
            if let Some(point) = super::constraints::pointer_at(context, surface) {
                super::constraints::activate(connection, objects, context, surface, point)?;
            }
        }
        (
            Some(Object::LockedPointer {
                surface,
                active,
                hint,
                ..
            }),
            0,
        )
        | (
            Some(Object::ConfinedPointer {
                surface,
                active,
                hint,
                ..
            }),
            0,
        ) => {
            let (surface, active, hint) = (*surface, *active, *hint);
            objects.remove(&id);
            connection.unregister_interface(id);
            if active {
                super::constraints::release(context, surface, hint);
            }
        }
        (Some(Object::LockedPointer { .. }), 1) => {
            let x = f64::from(reader.int()?) / 256.0;
            let y = f64::from(reader.int()?) / 256.0;
            if let Some(Object::LockedPointer { pending, .. }) = objects.get_mut(&id) {
                pending.hint = Some((x, y));
            }
        }
        (Some(Object::LockedPointer { .. }), 2) | (Some(Object::ConfinedPointer { .. }), 1) => {
            let region = reader.uint()?;
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("pointer constraint region is invalid"));
            }
            let region = super::constraints::region_of(objects, region);
            if let Some(
                Object::LockedPointer { pending, .. } | Object::ConfinedPointer { pending, .. },
            ) = objects.get_mut(&id)
            {
                pending.region = Some(region);
            }
        }

        // zwp_keyboard_shortcuts_inhibit_manager_v1 & inhibitor
        (Some(Object::KeyboardShortcutsInhibitManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::KeyboardShortcutsInhibitManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("shortcut inhibitor target is not a surface"));
            }
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("shortcut inhibitor seat is invalid"));
            }
            if objects.values().any(|obj| {
                matches!(obj, Object::KeyboardShortcutsInhibitor { surface: s } if *s == surface)
            }) {
                return Err(protocol_error("shortcuts already inhibited for surface"));
            }
            objects.insert(new_id, Object::KeyboardShortcutsInhibitor { surface });
            connection.register_interface(new_id, "zwp_keyboard_shortcuts_inhibitor_v1");
            context
                .input
                .locked()
                .shortcut_inhibitors
                .insert((context.client_id, surface));
            connection.send(new_id, 0, Arguments::new())?;
        }
        (Some(Object::KeyboardShortcutsInhibitor { surface }), 0) => {
            let surface = *surface;
            objects.remove(&id);
            connection.unregister_interface(id);
            context
                .input
                .locked()
                .shortcut_inhibitors
                .remove(&(context.client_id, surface));
        }

        // wp_linux_drm_syncobj_manager_v1, surface, timeline
        (Some(Object::LinuxDrmSyncobjManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::LinuxDrmSyncobjManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("syncobj surface target is not a surface"));
            }
            if objects.values().any(
                |obj| matches!(obj, Object::SyncobjSurface { surface: s, .. } if *s == surface),
            ) {
                return Err(protocol_error("surface already has a syncobj surface"));
            }
            objects.insert(
                new_id,
                Object::SyncobjSurface {
                    surface,
                    acquire: None,
                    release: None,
                },
            );
            connection.register_interface(new_id, "wp_linux_drm_syncobj_surface_v1");
        }
        (Some(Object::LinuxDrmSyncobjManager), 2) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("syncobj timeline missing fd"))?;
            let device = context
                .gpu
                .dmabuf
                .locked()
                .as_ref()
                .and_then(|s| s.syncobj.clone())
                .ok_or_else(|| protocol_error("DRM syncobj is not enabled"))?;
            let timeline = device
                .import_timeline(fd.as_fd())
                .map_err(|_| protocol_error("invalid DRM syncobj timeline fd"))?;
            objects.insert(new_id, Object::SyncobjTimeline(Arc::new(timeline)));
            connection.register_interface(new_id, "wp_linux_drm_syncobj_timeline_v1");
        }
        (Some(Object::SyncobjSurface { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SyncobjSurface { .. }), 1 | 2) => {
            let is_acquire = message.opcode == 1;
            let timeline_id = reader.uint()?;
            let point_hi = reader.uint()?;
            let point_lo = reader.uint()?;
            let point = (u64::from(point_hi) << 32) | u64::from(point_lo);
            let Some(Object::SyncobjTimeline(timeline)) = objects.get(&timeline_id) else {
                return Err(protocol_error("syncobj point timeline is invalid"));
            };
            let timeline = Arc::clone(timeline);
            if let Some(Object::SyncobjSurface {
                acquire, release, ..
            }) = objects.get_mut(&id)
            {
                if is_acquire {
                    *acquire = Some((timeline_id, timeline, point));
                } else {
                    *release = Some((timeline_id, timeline, point));
                }
            }
        }
        (Some(Object::SyncobjTimeline(_)), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_linux_dmabuf_v1`, its params and feedback objects, and the
/// `wl_buffer`s made from them.
fn dispatch_dmabuf(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get_mut(&id), message.opcode) {
        (
            Some(
                Object::LinuxDmabuf { .. }
                | Object::DmabufParams { .. }
                | Object::DmabufFeedback { .. }
                | Object::DmabufBuffer(_),
            ),
            0,
        ) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(&mut Object::LinuxDmabuf { version }), 1) => {
            let params = read_new_id(&message.body, objects)?;
            objects.insert(
                params,
                Object::DmabufParams {
                    planes: Vec::new(),
                    used: false,
                    version,
                },
            );
            connection.register_interface(params, "zwp_linux_buffer_params_v1");
            connection.register_fd_event(params, 1, 1);
        }
        (Some(&mut Object::LinuxDmabuf { version }), 2 | 3) if version >= 4 => {
            let feedback = reader.uint()?;
            let surface = if message.opcode == 3 {
                let surface = reader.uint()?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("dma-buf feedback target is not a surface"));
                }
                Some(surface)
            } else {
                None
            };
            ensure_new_id(objects, feedback)?;
            let scanout = surface.is_some_and(|surface| shown_fullscreen(context, surface));
            objects.insert(
                feedback,
                Object::DmabufFeedback {
                    version,
                    surface,
                    scanout,
                },
            );
            connection.register_interface(feedback, "zwp_linux_dmabuf_feedback_v1");
            send_dmabuf_feedback(connection, feedback, version, scanout, context)?;
        }
        // set_sampling_device (version 6): Crystal imports on one device,
        // so the hint changes nothing, but its size is checked.
        (Some(Object::DmabufParams { version, .. }), 4) if *version >= 6 => {
            if reader.array()?.len() != std::mem::size_of::<u64>() {
                return Err(protocol_error("invalid_dev_t_size: device is not a dev_t"));
            }
        }
        (Some(Object::DmabufParams { planes, used, .. }), 1) => {
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("dma-buf plane missing fd"))?;
            let index = reader.uint()?;
            let offset = reader.uint()?;
            let stride = reader.uint()?;
            let modifier = (u64::from(reader.uint()?) << 32) | u64::from(reader.uint()?);
            if *used {
                return Err(protocol_error("dma-buf params already used"));
            }
            // Crystal takes single-plane RGB formats only.
            if index != 0 {
                return Err(protocol_error("dma-buf plane index out of bounds"));
            }
            if !planes.is_empty() {
                return Err(protocol_error("dma-buf plane already set"));
            }
            planes.push(DmabufPlane {
                fd,
                offset,
                stride,
                modifier,
            });
        }
        (Some(Object::DmabufParams { planes, used, .. }), 2 | 3) => {
            let immediate = message.opcode == 3;
            let buffer = if immediate {
                Some(reader.uint()?)
            } else {
                None
            };
            let width = reader.int()?;
            let height = reader.int()?;
            let format = reader.uint()?;
            let flags = reader.uint()?;
            if std::mem::replace(used, true) {
                return Err(protocol_error("dma-buf params already used"));
            }
            let planes = std::mem::take(planes);
            let support = context.gpu.dmabuf.locked().clone();
            let made = support
                .ok_or("dma-buf import is not enabled")
                .and_then(|support| client_dmabuf(&support, planes, width, height, format, flags));
            match (made, buffer) {
                (Ok(dmabuf), Some(buffer)) => {
                    ensure_new_id(objects, buffer)?;
                    objects.insert(buffer, Object::DmabufBuffer(Arc::new(dmabuf)));
                    connection.register_interface(buffer, "wl_buffer");
                }
                (Ok(dmabuf), None) => {
                    let buffer = context.next_server_id;
                    context.next_server_id += 1;
                    objects.insert(buffer, Object::DmabufBuffer(Arc::new(dmabuf)));
                    connection.register_interface(buffer, "wl_buffer");
                    connection.send(id, 0, Arguments::new().new_id(buffer))?;
                }
                (Err(reason), Some(_)) => return Err(protocol_error(reason)),
                (Err(_), None) => connection.send(id, 1, Arguments::new())?,
            }
        }
        _ => return Err(protocol_error("invalid dma-buf opcode")),
    }
    Ok(())
}

/// Checks a client's dma-buf description against what the renderer
/// imports. The GPU checks the layout again when it imports the buffer.
fn client_dmabuf(
    support: &DmabufSupport,
    mut planes: Vec<DmabufPlane>,
    width: i32,
    height: i32,
    fourcc: u32,
    flags: u32,
) -> Result<ClientBuffer, &'static str> {
    let Some(plane) = planes.pop().filter(|_| planes.is_empty()) else {
        return Err("dma-buf needs exactly one plane");
    };
    let format =
        crystal_sys::gpu::Format::from_fourcc(fourcc).ok_or("unsupported dma-buf format")?;
    if !support.supports(fourcc, plane.modifier) {
        return Err("unsupported dma-buf format and modifier");
    }
    if !(1..=MAX_DMABUF_EXTENT).contains(&width) || !(1..=MAX_DMABUF_EXTENT).contains(&height) {
        return Err("invalid dma-buf size");
    }
    // Y-invert, interlaced, and bottom-first buffers are not drawn.
    if flags != 0 {
        return Err("unsupported dma-buf flags");
    }
    let (width, height) = (width as u32, height as u32);
    if plane.stride < width * 4 {
        return Err("dma-buf stride too small");
    }
    let mut file = File::from(plane.fd);
    let size =
        io::Seek::seek(&mut file, io::SeekFrom::End(0)).map_err(|_| "dma-buf has no size")?;
    let needed = u64::from(plane.offset) + u64::from(plane.stride) * u64::from(height);
    if size < needed {
        return Err("dma-buf smaller than its layout");
    }
    Ok(ClientBuffer::new(crystal_sys::gpu::Dmabuf {
        width,
        height,
        format,
        modifier: plane.modifier,
        planes: vec![crystal_sys::gpu::DmabufPlane {
            fd: OwnedFd::from(file),
            offset: plane.offset,
            stride: plane.stride,
        }],
    }))
}

/// The surface is a fullscreen window.
fn shown_fullscreen(context: &ClientContext<'_>, surface: u32) -> bool {
    context.shared.locked().iter().any(|snapshot| {
        (snapshot.client_id, snapshot.surface_id) == (context.client_id, surface)
            && snapshot.kind == SurfaceKind::Application
            && snapshot.fullscreen
    })
}

/// Tells windows that became fullscreen, or stopped being so, which buffers
/// suit them now.
pub(super) fn send_pending_dmabuf_feedback(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let mut changed = Vec::new();
    for (&id, object) in objects.iter_mut() {
        if let Object::DmabufFeedback {
            version,
            surface: Some(surface),
            scanout,
        } = object
        {
            let wanted = shown_fullscreen(context, *surface);
            if std::mem::replace(scanout, wanted) != wanted {
                changed.push((id, *version, wanted));
            }
        }
    }
    let scans_out = |support: &Arc<DmabufSupport>| !support.scanout.is_empty();
    if changed.is_empty() || !context.gpu.dmabuf.locked().as_ref().is_some_and(scans_out) {
        return Ok(());
    }
    for (id, version, scanout) in changed {
        send_dmabuf_feedback(connection, id, version, scanout, context)?;
    }
    Ok(())
}

/// Feedback tranches: what the display scans out first, when `scanout`,
/// then every format and modifier; all on the main device. Version 6
/// drops `main_device` and flags the second tranche for sampling.
fn send_dmabuf_feedback(
    connection: &mut Connection,
    feedback: u32,
    version: u32,
    scanout: bool,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    const FLAG_SCANOUT: u32 = 1;
    const FLAG_SAMPLING: u32 = 2;
    let support = context.gpu.dmabuf.locked().clone();
    let Some(support) = support else {
        return Err(protocol_error("dma-buf import is not enabled"));
    };
    let size = (support.formats.len() * 16) as u32;
    connection.send_fd(
        feedback,
        1,
        Arguments::new().uint(size),
        support.table.as_fd(),
    )?;
    let device = support.main_device.to_ne_bytes();
    if version < 6 {
        connection.send(feedback, 2, Arguments::new().array(&device))?;
    }
    let all: Vec<u16> = (0..support.formats.len() as u16).collect();
    let preferred = (scanout && !support.scanout.is_empty())
        .then_some((support.scanout.as_slice(), FLAG_SCANOUT));
    let sampling = if version >= 6 { FLAG_SAMPLING } else { 0 };
    for (indices, flags) in preferred.into_iter().chain([(all.as_slice(), sampling)]) {
        let indices: Vec<u8> = indices
            .iter()
            .flat_map(|index| index.to_ne_bytes())
            .collect();
        connection.send(feedback, 4, Arguments::new().array(&device))?;
        connection.send(feedback, 5, Arguments::new().array(&indices))?;
        connection.send(feedback, 6, Arguments::new().uint(flags))?;
        connection.send(feedback, 3, Arguments::new())?;
    }
    connection.send(feedback, 0, Arguments::new())
}

/// Takes `surface` off the screen (null attach, or its role object was
/// destroyed): its window leaves the layout and its dma-buf is retired.
pub(super) fn unmap_surface(context: &mut ClientContext<'_>, surface: u32) {
    context.spare_pixels.remove(&surface);
    if context.on_output.remove(&surface) {
        context.output_changes.push((surface, false));
    }
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let now = Instant::now();
    let mut surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    surfaces.retain(|snapshot| {
        snapshot.client_id != context.client_id || snapshot.surface_id != surface
    });
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    if hub
        .wm
        .remove_window((context.client_id, surface), output, reserved, now)
    {
        if hub.keyboard_focus == Some((context.client_id, surface)) {
            let next = hub.wm.focused();
            set_keyboard_focus(&mut hub, next);
        }
        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
    }
    drop((hub, surfaces));
    with_a11y(context, |a11y, client| {
        a11y.window_gone(client, surface, true);
    });
    retire_dmabuf(context, surface, None);
    // An unmapped toplevel is detached from a toplevel drag.
    let mut clipboard = context.clipboard.locked();
    if let Some(drag) = clipboard.drag.as_mut()
        && drag.origin_client == context.client_id
        && drag
            .toplevel
            .is_some_and(|dragged| dragged.surface == surface)
    {
        drag.toplevel = None;
    }
}

/// The `wl_surface` of an `xdg_toplevel`.
fn toplevel_surface(objects: &HashMap<u32, Object>, toplevel: u32) -> Option<u32> {
    match objects.get(&toplevel) {
        Some(Object::XdgToplevel { xdg_surface, .. }) => xdg_role_surface(objects, *xdg_surface),
        _ => None,
    }
}

/// The `xdg_toplevel` behind an `xdg_surface`, if it has that role.
pub(super) fn xdg_toplevel_of(objects: &HashMap<u32, Object>, xdg_surface: u32) -> Option<u32> {
    match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { toplevel, .. }) => *toplevel,
        _ => None,
    }
}

/// The window `toplevel` (of `client`) is transient for, and whether it
/// is a modal dialog. Its own parent wins over another client's.
pub(super) fn transient_of(
    objects: &HashMap<u32, Object>,
    client: u64,
    toplevel: u32,
) -> (Option<crate::wm::WindowId>, bool) {
    match objects.get(&toplevel) {
        Some(Object::XdgToplevel {
            parent,
            foreign_parent,
            modal,
            ..
        }) => {
            let parent = parent
                .and_then(|parent| toplevel_surface(objects, parent))
                .map(|surface| (client, surface))
                .or(foreign_parent.map(|(_, window)| window));
            (parent, *modal && parent.is_some())
        }
        _ => (None, false),
    }
}

/// Applies `toplevel`'s parent and modal state to its window, if mapped.
pub(super) fn sync_transient(
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
    toplevel: u32,
) {
    let Some(surface) = toplevel_surface(objects, toplevel) else {
        return;
    };
    let (parent, modal) = transient_of(objects, context.client_id, toplevel);
    let id = (context.client_id, surface);
    let mut surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    if !hub.wm.set_transient(id, parent, modal) {
        return;
    }
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    if let Some(workspace) = hub.wm.window(id).map(|w| w.workspace) {
        hub.wm
            .relayout_workspace(workspace, output, reserved, Instant::now(), false);
    }
    // A new modal dialog takes the focus from its parent.
    if modal && hub.wm.focused() == parent {
        hub.wm.set_focused(parent);
        let focus = hub.wm.focused();
        set_keyboard_focus(&mut hub, focus);
    }
    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
}

fn surface_mapped(context: &ClientContext<'_>, surface: u32) -> bool {
    context
        .shared
        .locked()
        .iter()
        .any(|snapshot| snapshot.client_id == context.client_id && snapshot.surface_id == surface)
}

/// The client's drag with data source `source` has not ended (no drop or
/// cancellation yet).
fn drag_in_progress(context: &ClientContext<'_>, source: u32) -> bool {
    context
        .clipboard
        .locked()
        .drag
        .as_ref()
        .is_some_and(|drag| {
            !drag.dropped
                && drag.source.as_ref().is_some_and(|drag_source| {
                    drag_source.client == context.client_id && drag_source.source == source
                })
        })
}

/// Resolves an `xdg_toplevel_icon_v1` when it is assigned (its buffers are
/// immutable from then on): the buffer that best fits
/// [`TOPLEVEL_ICON_PIXELS`] is read once and shrunk. `None` for an empty
/// icon, which resets the toplevel to its default icon.
fn load_toplevel_icon(
    objects: &HashMap<u32, Object>,
    name: Option<String>,
    buffers: &[(u32, i32)],
) -> io::Result<Option<Arc<WindowIcon>>> {
    let mut best: Option<&Buffer> = None;
    for (buffer, _) in buffers {
        let Some(Object::Buffer(buffer)) = objects.get(buffer) else {
            return Err(protocol_error("toplevel icon buffer was destroyed"));
        };
        // The smallest buffer at least the wanted size, else the largest.
        let better = best.is_none_or(|current| {
            let wanted = TOPLEVEL_ICON_PIXELS;
            match (current.width >= wanted, buffer.width >= wanted) {
                (true, true) => buffer.width < current.width,
                (false, false) => buffer.width > current.width,
                (current_fits, _) => !current_fits,
            }
        });
        if better {
            best = Some(buffer);
        }
    }
    if name.is_none() && best.is_none() {
        return Ok(None);
    }
    let (size, pixels, titlebar) = match best {
        Some(buffer) => {
            let side = buffer.width as usize;
            let mut source = vec![0u32; side * side];
            read_buffer_rows(buffer, &mut source, (side, (0, 0)), 0..side, 0..side)?;
            if !buffer.argb {
                for pixel in &mut source {
                    *pixel |= 0xff00_0000;
                }
            }
            let size = buffer.width.min(TOPLEVEL_ICON_PIXELS);
            let pixels = if size == buffer.width {
                source.clone()
            } else {
                crystal_renderer::downscale_argb_box(
                    &source,
                    buffer.width,
                    buffer.width,
                    size,
                    size,
                )
            };
            let titlebar = crystal_renderer::downscale_argb_box(
                &source,
                buffer.width,
                buffer.width,
                TITLEBAR_ICON_PIXELS,
                TITLEBAR_ICON_PIXELS,
            );
            (size, Arc::from(pixels), Some(Arc::from(titlebar)))
        }
        None => (0, Arc::from(Vec::new()), None),
    };
    Ok(Some(Arc::new(WindowIcon {
        name,
        size,
        pixels,
        titlebar,
    })))
}

/// A committed toplevel icon change: kept for later buffer commits and
/// shown at once if the window is mapped.
pub(super) fn apply_toplevel_icon(
    context: &mut ClientContext<'_>,
    surface: u32,
    icon: Option<Arc<WindowIcon>>,
) {
    match &icon {
        Some(icon) => context.toplevel_icons.insert(surface, Arc::clone(icon)),
        None => context.toplevel_icons.remove(&surface),
    };
    if let Some(snapshot) =
        context.shared.locked().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface
        })
    {
        snapshot.icon = icon;
    }
}

/// `xdg_toplevel.move` / `resize`: a client-drawn title bar or border
/// was pressed, so start the same drag Crystal's own decorations start.
/// `edges` uses the protocol's bits (top 1, bottom 2, left 4, right 8).
/// `contact` is the finger or pen tip that pressed, `None` for a pointer
/// button: the drag then follows it until it lifts.
fn begin_client_drag(
    context: &ClientContext<'_>,
    surface: u32,
    resize: bool,
    edges: u32,
    contact: Option<Contact>,
) {
    let id = (context.client_id, surface);
    let surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    let Some(window) = surfaces
        .iter()
        .find(|s| s.client_id == id.0 && s.surface_id == id.1)
    else {
        return;
    };
    let held = match contact {
        None => hub
            .client_buttons
            .iter()
            .any(|&(client, _)| client == id.0)
            .then_some((hub.pointer_x, hub.pointer_y)),
        Some(Contact::Touch(touch)) => hub
            .touch_points
            .get(&touch)
            .filter(|point| point.client == id.0)
            .map(|point| point.at),
        Some(Contact::Tool(tool)) => super::tablet::held_at(&hub, tool, id.0),
    };
    let Some((px, py)) = held else {
        return;
    };
    if hub.wm.is_phone() || window.fullscreen {
        return;
    }
    if resize && (hub.wm.is_window_tiled(id) || window.maximized) {
        return;
    }
    // The finger or pen takes the pointer's place for the drag.
    if let Some(contact) = contact {
        hub.pointer_x = px;
        hub.pointer_y = py;
        hub.contact_drag = Some(contact);
        match contact {
            Contact::Touch(touch) => {
                hub.touch_points.remove(&touch);
            }
            Contact::Tool(tool) => super::tablet::lift_for_drag(&mut hub, tool),
        }
    }
    let tiled = hub.wm.is_window_tiled(id);
    if resize {
        let start = content_rect(window);
        begin_resize(&mut hub, id, (px, py), start, ResizeEdges::from_xdg(edges));
    } else if tiled {
        hub.swap_dragging = Some(id);
    } else {
        hub.dragging = Some(MoveDrag {
            client: id.0,
            surface: id.1,
            offset_x: px - f64::from(window.x),
            offset_y: py - f64::from(window.y),
            start_x: px,
            start_y: py,
            moved: false,
            snap_target: None,
        });
    }
    // The drag owns the pointer until the button (or contact) is released.
    update_pointer_focus(&mut hub, None);
}

/// Moves the toplevel attached to a drag so its content starts at
/// `position`, as an interactive move would. A tiled window floats first.
pub(super) fn move_dragged_toplevel(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    position: (i32, i32),
    (output, reserved): ((u32, u32), (u32, u32)),
) {
    if hub.wm.is_phone() {
        return;
    }
    if hub.wm.is_window_tiled(id)
        && hub
            .wm
            .set_window_floating(id, true, output, reserved, Instant::now())
    {
        sync_wm_to_surfaces_and_configure(hub, surfaces);
    }
    let Some(window) = surfaces
        .iter_mut()
        .find(|window| (window.client_id, window.surface_id) == id)
    else {
        return;
    };
    if window.maximized || window.fullscreen {
        return;
    }
    (window.x, window.y) = position;
    let frame = frame_of(content_rect(window), false, false, window.client_decorated);
    if let Some(w) = hub.wm.window_mut(id) {
        w.float_frame = frame;
        w.target_frame = frame;
        w.snapped = None;
    }
    follow_anchors(surfaces);
}
