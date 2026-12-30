//! Wayland global advertisement, and the accept loop that serves the public
//! socket and the `wp_security_context_v1` listeners.

use super::{
    ClientShared, GLOBAL_A11Y_BRIDGE, GLOBAL_A11Y_CONSUMER, GLOBAL_A11Y_PROVIDER,
    GLOBAL_AGENT_LAUNCHER, GLOBAL_ALPHA_MODIFIER, GLOBAL_BACKGROUND_EFFECT,
    GLOBAL_CAPTURE_LAUNCHER, GLOBAL_COLOR_MANAGER, GLOBAL_COLOR_REPRESENTATION,
    GLOBAL_COMMIT_TIMING, GLOBAL_COMPOSITOR, GLOBAL_CONTENT_TYPE, GLOBAL_CRYSTAL_CAPTURE,
    GLOBAL_CRYSTAL_GLASS, GLOBAL_CRYSTAL_SHELL, GLOBAL_CRYSTAL_THEME, GLOBAL_CURSOR_SHAPE,
    GLOBAL_DATA_DEVICE_MANAGER, GLOBAL_DECORATION_MANAGER, GLOBAL_FIFO, GLOBAL_FIXES,
    GLOBAL_FOREIGN_EXPORTER_V1, GLOBAL_FOREIGN_EXPORTER_V2, GLOBAL_FOREIGN_IMPORTER_V1,
    GLOBAL_FOREIGN_IMPORTER_V2, GLOBAL_FRACTIONAL_SCALE, GLOBAL_FROG_COLOR_MANAGEMENT,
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
use crate::sync::Locked;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::net::{UnixListener, UnixStream};
use crystal_sys::poll::{MAX_FDS, PollFd, Waker};
use crystal_wayland::{Arguments, Connection};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Listening sockets open at once: the accept loop polls each with its
/// `close_fd`, next to the public socket and two wakers, in one
/// [`MAX_FDS`] poll set.
pub(super) const MAX_SANDBOX_LISTENERS: usize = (MAX_FDS - 3) / 2;
/// Listeners one connection may commit. Flatpak makes one per app instance
/// from a short-lived connection, so this only stops one client filling the
/// whole set.
pub(super) const MAX_SANDBOX_LISTENERS_PER_CLIENT: usize = 4;

/// Committed `wp_security_context_v1` listeners, served by the inner
/// server's accept loop in its one poll set (no thread per listener).
#[derive(Default)]
pub(super) struct SandboxListeners {
    state: Mutex<SandboxState>,
    /// Tells the accept loop to pick up new listeners. `None` only in tests
    /// that serve a connection without an accept loop: they cannot commit.
    waker: Option<Waker>,
}

#[derive(Default)]
struct SandboxState {
    /// Committed, not yet taken by the accept loop.
    pending: Vec<SandboxListener>,
    /// Live listeners by the connection that committed them.
    per_client: HashMap<u64, usize>,
    live: usize,
}

pub(super) struct SandboxListener {
    listener: UnixListener,
    close_fd: OwnedFd,
    context: SecurityContext,
    owner: u64,
}

impl SandboxListeners {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            state: Mutex::default(),
            waker: Some(Waker::new()?),
        })
    }

    /// Hands a committed listener to the accept loop, or refuses it when
    /// the caps are reached.
    pub(super) fn add(
        &self,
        owner: u64,
        listener: UnixListener,
        close_fd: OwnedFd,
        context: SecurityContext,
    ) -> Result<(), &'static str> {
        let Some(waker) = &self.waker else {
            return Err("security context listener unavailable");
        };
        let mut state = self.state.locked();
        if state.live >= MAX_SANDBOX_LISTENERS {
            return Err("too many wp_security_context_v1 listeners");
        }
        let count = state.per_client.entry(owner).or_default();
        if *count >= MAX_SANDBOX_LISTENERS_PER_CLIENT {
            return Err("too many wp_security_context_v1 listeners for this client");
        }
        *count += 1;
        state.live += 1;
        state.pending.push(SandboxListener {
            listener,
            close_fd,
            context,
            owner,
        });
        drop(state);
        waker.wake();
        Ok(())
    }

    /// Moves newly committed listeners into `active`.
    fn take_pending(&self, active: &mut Vec<SandboxListener>) {
        if let Some(waker) = &self.waker {
            waker.drain();
        }
        active.append(&mut self.state.locked().pending);
    }

    /// A listener closed: frees its place under the caps.
    fn retire(&self, listener: SandboxListener) {
        let mut state = self.state.locked();
        state.live = state.live.saturating_sub(1);
        if let Some(count) = state.per_client.get_mut(&listener.owner) {
            *count -= 1;
            if *count == 0 {
                state.per_client.remove(&listener.owner);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn live(&self) -> usize {
        self.state.locked().live
    }
}

/// Serves the public socket and every sandbox listener from one thread,
/// blocked in one poll set until a connection, a new listener, a closed
/// `close_fd`, or `stop`.
pub(super) fn run_accept_loop(
    listener: UnixListener,
    stop: &AtomicBool,
    stop_waker: &Waker,
    shared: ClientShared,
    protocol_errors: Arc<AtomicU64>,
) {
    let mut next_client = 1u64;
    // Held back so that running out of descriptors (`EMFILE`) cannot stop
    // accepting for good: freeing it lets the pending connection be taken
    // and refused.
    let mut spare = File::open("/dev/null").ok();
    let sandbox = Arc::clone(&shared.sandbox);
    let mut active: Vec<SandboxListener> = Vec::new();
    let spawn = |stream: UnixStream, client_id: u64, context: Option<SecurityContext>| {
        let shared = shared.clone();
        let errors = Arc::clone(&protocol_errors);
        let sandboxed = context.is_some();
        let spawned = std::thread::Builder::new().spawn(move || {
            if let Err(error) =
                serve_client_with_security(stream, client_id, false, shared, context)
                && !peer_shutdown(&error)
            {
                errors.fetch_add(1, Ordering::Relaxed);
                let kind = if sandboxed {
                    "sandboxed client"
                } else {
                    "client"
                };
                eprintln!("crystal-inner: {kind} {client_id} protocol failure: {error}");
            }
        });
        if let Err(error) = spawned {
            eprintln!("crystal-inner: cannot serve client {client_id}: {error}");
        }
    };
    while !stop.load(Ordering::Relaxed) {
        let mut ready = [false; MAX_FDS];
        {
            let mut fds = Vec::with_capacity(3 + 2 * active.len());
            fds.push(PollFd::readable(listener.as_fd()));
            fds.push(PollFd::readable(stop_waker.as_fd()));
            if let Some(waker) = &sandbox.waker {
                fds.push(PollFd::readable(waker.as_fd()));
            }
            for entry in &active {
                fds.push(PollFd::readable(entry.listener.as_fd()));
                fds.push(PollFd::readable(entry.close_fd.as_fd()));
            }
            if crystal_sys::poll::wait(&mut fds, None).is_err() {
                break;
            }
            for (slot, fd) in ready.iter_mut().zip(&fds) {
                *slot = fd.is_ready();
            }
        }
        if ready[0] {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        spawn(stream, next_client, None);
                        next_client += 1;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) if spare.take().is_some() => {
                        let retried = listener.accept();
                        spare = File::open("/dev/null").ok();
                        match retried {
                            Ok(_) => {
                                eprintln!("crystal-inner: out of descriptors, refused a client")
                            }
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => return,
                        }
                    }
                    Err(_) => return,
                }
            }
        }
        let base = 2 + usize::from(sandbox.waker.is_some());
        // Back to front, so removing an entry keeps the earlier indexes.
        for index in (0..active.len()).rev() {
            let (accept_ready, closed) = (ready[base + 2 * index], ready[base + 2 * index + 1]);
            let mut keep = !closed;
            while keep && accept_ready {
                match active[index].listener.accept() {
                    Ok((stream, _)) => {
                        let client_id = NEXT_SANDBOX_CLIENT_ID.fetch_add(1, Ordering::Relaxed);
                        spawn(stream, client_id, Some(active[index].context.clone()));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    // A broken listener (or no descriptors) is dropped
                    // rather than polled hot.
                    Err(_) => keep = false,
                }
            }
            if !keep {
                sandbox.retire(active.swap_remove(index));
            }
        }
        if base == 3 && ready[2] {
            sandbox.take_pending(&mut active);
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
    /// `crystal_a11y_bridge_v1`, and nothing else: the bridge draws no
    /// windows and takes no input.
    pub(super) a11y_bridge: bool,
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
        a11y_bridge,
        dmabuf,
        syncobj,
        sandboxed,
    } = offer;
    if a11y_bridge {
        return connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_A11Y_BRIDGE)
                .string("crystal_a11y_bridge_v1")
                .uint(a11y::wire::BRIDGE_VERSION),
        );
    }
    if dmabuf {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_LINUX_DMABUF)
                .string("zwp_linux_dmabuf_v1")
                .uint(LINUX_DMABUF_VERSION),
        )?;
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_FROG_COLOR_MANAGEMENT)
                .string("frog_color_management_factory_v1")
                .uint(1),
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
        // Starting `crystal-agent` gives the caller nothing either: the one
        // the compositor starts sees windows only once the person allows.
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_AGENT_LAUNCHER)
                .string("crystal_agent_launcher_v1")
                .uint(crate::a11y::wire::LAUNCHER_VERSION),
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
