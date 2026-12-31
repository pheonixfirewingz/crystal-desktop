//! `wl_display` and `wl_registry` requests: sync, binding globals.

use super::dispatch::seat_capabilities;
use super::{
    ClientContext, GLOBAL_A11Y_BRIDGE, GLOBAL_A11Y_CONSUMER, GLOBAL_A11Y_PROVIDER,
    GLOBAL_AGENT_LAUNCHER, GLOBAL_ALPHA_MODIFIER, GLOBAL_BACKGROUND_EFFECT,
    GLOBAL_CAPTURE_LAUNCHER, GLOBAL_COLOR_MANAGER, GLOBAL_COLOR_REPRESENTATION,
    GLOBAL_COMMIT_TIMING, GLOBAL_COMPOSITOR, GLOBAL_CONTENT_TYPE, GLOBAL_CRYSTAL_CAPTURE,
    GLOBAL_CRYSTAL_GLASS, GLOBAL_CRYSTAL_SCROLL, GLOBAL_CRYSTAL_SHELL, GLOBAL_CRYSTAL_THEME,
    GLOBAL_CURSOR_SHAPE, GLOBAL_DATA_DEVICE_MANAGER, GLOBAL_DECORATION_MANAGER, GLOBAL_FIFO,
    GLOBAL_FIXES, GLOBAL_FOREIGN_EXPORTER_V1, GLOBAL_FOREIGN_EXPORTER_V2,
    GLOBAL_FOREIGN_IMPORTER_V1, GLOBAL_FOREIGN_IMPORTER_V2, GLOBAL_FRACTIONAL_SCALE,
    GLOBAL_FROG_COLOR_MANAGEMENT, GLOBAL_IDLE_INHIBIT, GLOBAL_INPUT_METHOD,
    GLOBAL_INPUT_TIMESTAMPS, GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT, GLOBAL_LINUX_DMABUF,
    GLOBAL_LINUX_DRM_SYNCOBJ, GLOBAL_OUTPUT, GLOBAL_POINTER_CONSTRAINTS, GLOBAL_POINTER_GESTURES,
    GLOBAL_POINTER_WARP, GLOBAL_PRESENTATION, GLOBAL_PRIMARY_SELECTION, GLOBAL_RELATIVE_POINTER,
    GLOBAL_SEAT, GLOBAL_SECURITY_CONTEXT, GLOBAL_SESSION_MANAGER, GLOBAL_SHM,
    GLOBAL_SINGLE_PIXEL_BUFFER, GLOBAL_SUBCOMPOSITOR, GLOBAL_SYSTEM_BELL, GLOBAL_TABLET_MANAGER,
    GLOBAL_TEARING_CONTROL, GLOBAL_TEXT_INPUT, GLOBAL_TOPLEVEL_DRAG, GLOBAL_TOPLEVEL_ICON,
    GLOBAL_TOPLEVEL_TAG, GLOBAL_VIEWPORTER, GLOBAL_VIRTUAL_KEYBOARD, GLOBAL_WM_DIALOG,
    GLOBAL_XDG_ACTIVATION, GLOBAL_XDG_OUTPUT, GLOBAL_XDG_SESSION_MANAGER, GLOBAL_XDG_WM_BASE,
    GlobalOffer, LINUX_DMABUF_VERSION, Object, OutputState, TOPLEVEL_ICON_PIXELS, announce_globals,
    capture_wire, color_management, ensure_new_id, error, input_method, object_error,
    object_interface, protocol, protocol_error, read_new_id, send_output, with_a11y,
};
use crate::a11y;
use crate::sync::Locked;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::io;

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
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
                        a11y_bridge: crate::a11y::is_bridge_client(context.client_id) && !sandboxed,
                        dmabuf,
                        syncobj,
                        sandboxed,
                    },
                )?;
                // Displays beyond the primary: older registries first catch
                // up, so the new one is the only one told of them here.
                super::events::send_pending_heads(connection, objects, context)?;
                for head in context.announced_heads.clone() {
                    super::events::announce_head(connection, id, head)?;
                }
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
                    Object::Output { version, head: 0 }
                }
                // A display that went since it was announced still binds;
                // its output then describes nothing.
                (name, "wl_output")
                    if name > super::GLOBAL_EXTRA_OUTPUT && (1..=4).contains(&version) =>
                {
                    Object::Output {
                        version,
                        head: name - super::GLOBAL_EXTRA_OUTPUT,
                    }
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
                (GLOBAL_CRYSTAL_SCROLL, "crystal_scroll_v1")
                    if version == protocol::CRYSTAL_SCROLL_VERSION =>
                {
                    Object::CrystalScroll
                }
                (GLOBAL_CRYSTAL_CAPTURE, "crystal_capture_v1")
                    if context.capture_client
                        && context.security_context.is_none()
                        && version == capture_wire::VERSION =>
                {
                    connection.register_fd_event(id, capture_wire::REQ_CAPTURE, 1);
                    connection.register_fd_event(id, capture_wire::REQ_CONNECT, 1);
                    Object::CrystalCapture
                }
                (GLOBAL_CAPTURE_LAUNCHER, "crystal_capture_launcher_v1")
                    if context.security_context.is_none()
                        && version == capture_wire::LAUNCHER_VERSION =>
                {
                    Object::CaptureLauncher
                }
                (GLOBAL_AGENT_LAUNCHER, "crystal_agent_launcher_v1")
                    if context.security_context.is_none()
                        && version == a11y::wire::LAUNCHER_VERSION =>
                {
                    connection.register_fd_event(id, a11y::wire::LAUNCHER_REQ_START, 2);
                    Object::AgentLauncher { started: false }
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
                (GLOBAL_A11Y_BRIDGE, "crystal_a11y_bridge_v1")
                    if crate::a11y::is_bridge_client(context.client_id)
                        && context.security_context.is_none()
                        && version == a11y::wire::BRIDGE_VERSION
                        && !objects
                            .values()
                            .any(|object| matches!(object, Object::A11yBridge)) =>
                {
                    connection.register_fd_event(id, a11y::wire::BRIDGE_REQ_SNAPSHOT, 1);
                    Object::A11yBridge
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
                (GLOBAL_FROG_COLOR_MANAGEMENT, "frog_color_management_factory_v1")
                    if version == 1 && context.gpu.dmabuf.locked().is_some() =>
                {
                    Object::FrogColorManager
                }
                // No such global at that version: wl_display.invalid_object,
                // as libwayland reports it.
                _ => {
                    return Err(object_error(
                        1,
                        error::DISPLAY_INVALID_OBJECT,
                        &format!(
                            "wl_registry@{}: invalid global {interface} ({name}) version {version}",
                            message.sender_id
                        ),
                    ));
                }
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
                Some(&Object::Output { version, head }) => {
                    if let Some(state) = OutputState::of_head(context, head) {
                        send_output(connection, objects, id, &state, version)?;
                    }
                    // Surfaces already shown on its display enter it.
                    context.outputs_dirty = true;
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
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
