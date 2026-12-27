//! Wayland global advertisement and `wp_security_context_v1` listener threads.

use super::{
    ClientShared, GLOBAL_A11Y_CONSUMER, GLOBAL_A11Y_PROVIDER, GLOBAL_ALPHA_MODIFIER,
    GLOBAL_BACKGROUND_EFFECT, GLOBAL_CAPTURE_LAUNCHER, GLOBAL_COLOR_MANAGER,
    GLOBAL_COLOR_REPRESENTATION, GLOBAL_COMMIT_TIMING, GLOBAL_COMPOSITOR, GLOBAL_CONTENT_TYPE,
    GLOBAL_CRYSTAL_CAPTURE, GLOBAL_CRYSTAL_GLASS, GLOBAL_CRYSTAL_SHELL, GLOBAL_CRYSTAL_THEME,
    GLOBAL_CURSOR_SHAPE, GLOBAL_DATA_DEVICE_MANAGER, GLOBAL_DECORATION_MANAGER, GLOBAL_FIFO,
    GLOBAL_FIXES, GLOBAL_FOREIGN_EXPORTER_V1, GLOBAL_FOREIGN_EXPORTER_V2,
    GLOBAL_FOREIGN_IMPORTER_V1, GLOBAL_FOREIGN_IMPORTER_V2, GLOBAL_FRACTIONAL_SCALE,
    GLOBAL_IDLE_INHIBIT, GLOBAL_INPUT_METHOD, GLOBAL_INPUT_TIMESTAMPS,
    GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT, GLOBAL_LINUX_DMABUF, GLOBAL_LINUX_DRM_SYNCOBJ,
    GLOBAL_OUTPUT, GLOBAL_POINTER_CONSTRAINTS, GLOBAL_POINTER_GESTURES, GLOBAL_POINTER_WARP,
    GLOBAL_PRESENTATION, GLOBAL_PRIMARY_SELECTION, GLOBAL_RELATIVE_POINTER, GLOBAL_SEAT,
    GLOBAL_SECURITY_CONTEXT, GLOBAL_SESSION_MANAGER, GLOBAL_SHM, GLOBAL_SINGLE_PIXEL_BUFFER,
    GLOBAL_SUBCOMPOSITOR, GLOBAL_SYSTEM_BELL, GLOBAL_TABLET_MANAGER, GLOBAL_TEARING_CONTROL,
    GLOBAL_TEXT_INPUT, GLOBAL_TOPLEVEL_DRAG, GLOBAL_TOPLEVEL_ICON, GLOBAL_TOPLEVEL_TAG,
    GLOBAL_VIEWPORTER, GLOBAL_VIRTUAL_KEYBOARD, GLOBAL_WM_DIALOG, GLOBAL_XDG_ACTIVATION,
    GLOBAL_XDG_OUTPUT, GLOBAL_XDG_SESSION_MANAGER, GLOBAL_XDG_WM_BASE, LINUX_DMABUF_VERSION,
    NEXT_SANDBOX_CLIENT_ID, SecurityContext, capture_wire, color_management, input_method,
    peer_shutdown, protocol, serve_client_with_security,
};
use crate::a11y;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::net::UnixListener;
use crystal_sys::poll::PollFd;
use crystal_wayland::{Arguments, Connection};
use std::io;
use std::sync::atomic::Ordering;

pub(super) fn run_security_context_listener(
    listener: UnixListener,
    close_fd: OwnedFd,
    sec_ctx: SecurityContext,
    shared_state: ClientShared,
) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let client_id = NEXT_SANDBOX_CLIENT_ID.fetch_add(1, Ordering::Relaxed);
                let shared = shared_state.clone();
                let ctx = sec_ctx.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("sec-client-{client_id}"))
                    .spawn(move || {
                        if let Err(error) =
                            serve_client_with_security(stream, client_id, false, shared, Some(ctx))
                            && !peer_shutdown(&error)
                        {
                            eprintln!(
                                "crystal-inner: sandboxed client {client_id} protocol failure: {error}"
                            );
                        }
                    });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [
                    PollFd::readable(listener.as_fd()),
                    PollFd::readable(close_fd.as_fd()),
                ];
                if crystal_sys::poll::wait(&mut fds, None).is_err() {
                    break;
                }
                if fds[1].is_ready() {
                    // close_fd signalled/closed: tear down the sandbox listener.
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Which of the optional globals one connection is offered.
#[derive(Clone, Copy, Debug)]
pub(super) struct GlobalOffer {
    /// The shell's own globals (`crystal_shell`, theme, glass, …).
    pub(super) trusted_shell: bool,
    /// `crystal_a11y_consumer_v1`.
    pub(super) a11y_consumer: bool,
    /// `crystal_capture_v1`.
    pub(super) capture: bool,
    /// The input-method and virtual-keyboard managers.
    pub(super) ime: bool,
    /// `zwp_linux_dmabuf_v1`.
    pub(super) dmabuf: bool,
    /// `wp_linux_drm_syncobj_manager_v1`.
    pub(super) syncobj: bool,
    /// The connection came through a `wp_security_context_v1` listener.
    pub(super) sandboxed: bool,
}

pub(super) fn announce_globals(
    connection: &mut Connection,
    registry: u32,
    offer: GlobalOffer,
) -> io::Result<()> {
    let GlobalOffer {
        trusted_shell,
        a11y_consumer,
        capture,
        ime,
        dmabuf,
        syncobj,
        sandboxed,
    } = offer;
    if dmabuf {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_LINUX_DMABUF)
                .string("zwp_linux_dmabuf_v1")
                .uint(LINUX_DMABUF_VERSION),
        )?;
        if syncobj {
            connection.send(
                registry,
                0,
                Arguments::new()
                    .uint(GLOBAL_LINUX_DRM_SYNCOBJ)
                    .string("wp_linux_drm_syncobj_manager_v1")
                    .uint(1),
            )?;
        }
    }
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_COMPOSITOR)
            .string("wl_compositor")
            .uint(7),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_SUBCOMPOSITOR)
            .string("wl_subcompositor")
            .uint(1),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_DATA_DEVICE_MANAGER)
            .string("wl_data_device_manager")
            .uint(4),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_DECORATION_MANAGER)
            .string("zxdg_decoration_manager_v1")
            .uint(2),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_VIEWPORTER)
            .string("wp_viewporter")
            .uint(1),
    )?;
    for (name, interface, version) in [
        (GLOBAL_PRESENTATION, "wp_presentation", 3),
        (GLOBAL_FIXES, "wl_fixes", 2),
        (GLOBAL_XDG_OUTPUT, "zxdg_output_manager_v1", 3),
        (GLOBAL_POINTER_WARP, "wp_pointer_warp_v1", 1),
        (GLOBAL_FIFO, "wp_fifo_manager_v1", 1),
        (GLOBAL_COMMIT_TIMING, "wp_commit_timing_manager_v1", 1),
        (GLOBAL_FOREIGN_EXPORTER_V1, "zxdg_exporter_v1", 1),
        (GLOBAL_FOREIGN_IMPORTER_V1, "zxdg_importer_v1", 1),
        (GLOBAL_FOREIGN_EXPORTER_V2, "zxdg_exporter_v2", 1),
        (GLOBAL_FOREIGN_IMPORTER_V2, "zxdg_importer_v2", 1),
        (GLOBAL_WM_DIALOG, "xdg_wm_dialog_v1", 1),
        (GLOBAL_CONTENT_TYPE, "wp_content_type_manager_v1", 1),
        (GLOBAL_TEARING_CONTROL, "wp_tearing_control_manager_v1", 1),
        (GLOBAL_ALPHA_MODIFIER, "wp_alpha_modifier_v1", 1),
        (GLOBAL_TOPLEVEL_TAG, "xdg_toplevel_tag_manager_v1", 1),
        (GLOBAL_SYSTEM_BELL, "xdg_system_bell_v1", 1),
        (GLOBAL_SESSION_MANAGER, "xx_session_manager_v1", 1),
        (GLOBAL_XDG_SESSION_MANAGER, "xdg_session_manager_v1", 1),
        (
            GLOBAL_INPUT_TIMESTAMPS,
            "zwp_input_timestamps_manager_v1",
            1,
        ),
        (
            GLOBAL_BACKGROUND_EFFECT,
            "ext_background_effect_manager_v1",
            1,
        ),
        (
            GLOBAL_COLOR_REPRESENTATION,
            "wp_color_representation_manager_v1",
            1,
        ),
        (GLOBAL_POINTER_GESTURES, "zwp_pointer_gestures_v1", 3),
        (
            GLOBAL_TABLET_MANAGER,
            "zwp_tablet_manager_v2",
            super::tablet::VERSION,
        ),
        (GLOBAL_TOPLEVEL_ICON, "xdg_toplevel_icon_manager_v1", 1),
        (GLOBAL_TOPLEVEL_DRAG, "xdg_toplevel_drag_manager_v1", 1),
        (GLOBAL_FRACTIONAL_SCALE, "wp_fractional_scale_manager_v1", 1),
        (
            GLOBAL_COLOR_MANAGER,
            "wp_color_manager_v1",
            color_management::MANAGER_VERSION,
        ),
        (
            GLOBAL_SINGLE_PIXEL_BUFFER,
            "wp_single_pixel_buffer_manager_v1",
            1,
        ),
        (GLOBAL_CURSOR_SHAPE, "wp_cursor_shape_manager_v1", 2),
        (GLOBAL_XDG_ACTIVATION, "xdg_activation_v1", 1),
        (
            GLOBAL_PRIMARY_SELECTION,
            "zwp_primary_selection_device_manager_v1",
            1,
        ),
        (
            GLOBAL_TEXT_INPUT,
            "zwp_text_input_manager_v3",
            input_method::TEXT_INPUT_VERSION,
        ),
        (GLOBAL_IDLE_INHIBIT, "zwp_idle_inhibit_manager_v1", 1),
        (
            GLOBAL_RELATIVE_POINTER,
            "zwp_relative_pointer_manager_v1",
            1,
        ),
        (GLOBAL_POINTER_CONSTRAINTS, "zwp_pointer_constraints_v1", 1),
        (
            GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT,
            "zwp_keyboard_shortcuts_inhibit_manager_v1",
            1,
        ),
    ] {
        connection.send(
            registry,
            0,
            Arguments::new().uint(name).string(interface).uint(version),
        )?;
    }
    if !sandboxed {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_SECURITY_CONTEXT)
                .string("wp_security_context_manager_v1")
                .uint(1),
        )?;
        // Starting `crystal-capture` gives the caller nothing: the one the
        // compositor starts asks the user.
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_CAPTURE_LAUNCHER)
                .string("crystal_capture_launcher_v1")
                .uint(capture_wire::LAUNCHER_VERSION),
        )?;
    }
    connection.send(
        registry,
        0,
        Arguments::new().uint(GLOBAL_SHM).string("wl_shm").uint(3),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_XDG_WM_BASE)
            .string("xdg_wm_base")
            .uint(7),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_SEAT)
            .string("wl_seat")
            .uint(11),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_OUTPUT)
            .string("wl_output")
            .uint(4),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_CRYSTAL_THEME)
            .string("crystal_theme_v1")
            .uint(protocol::CRYSTAL_THEME_VERSION),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_CRYSTAL_GLASS)
            .string("crystal_glass_v1")
            .uint(protocol::CRYSTAL_GLASS_VERSION),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_A11Y_PROVIDER)
            .string("crystal_a11y_provider_v1")
            .uint(a11y::wire::PROVIDER_VERSION),
    )?;
    if trusted_shell {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_CRYSTAL_SHELL)
                .string("crystal_shell_v1")
                .uint(protocol::CRYSTAL_SHELL_VERSION),
        )?;
    }
    // Pixels go only to the verified capture binary.
    if capture {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_CRYSTAL_CAPTURE)
                .string("crystal_capture_v1")
                .uint(capture_wire::VERSION),
        )?;
    }
    // Keys typed into text fields go only to the compositor's own input
    // method connection.
    if ime {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_INPUT_METHOD)
                .string("zwp_input_method_manager_v2")
                .uint(input_method::INPUT_METHOD_VERSION),
        )?;
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_VIRTUAL_KEYBOARD)
                .string("zwp_virtual_keyboard_manager_v1")
                .uint(input_method::VIRTUAL_KEYBOARD_VERSION),
        )?;
    }
    // I1: only on connections the compositor created for a consumer.
    if a11y_consumer {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_A11Y_CONSUMER)
                .string("crystal_a11y_consumer_v1")
                .uint(a11y::wire::CONSUMER_VERSION),
        )?;
    }
    Ok(())
}
