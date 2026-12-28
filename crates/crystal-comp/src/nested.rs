//! Outer Wayland client backend used to nest Crystal in a host compositor.
use crate::desktop::{Backend, InputEvent, Keymap, ScrollSource};
use crystal_renderer::Rect;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::shm::{Mapping, memfd};
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const COMPOSITOR: u32 = 4;
const SHM: u32 = 5;
const WM_BASE: u32 = 6;
const SURFACE: u32 = 7;
const XDG_SURFACE: u32 = 8;
const TOPLEVEL: u32 = 9;
const SEAT: u32 = 10;
const INHIBIT_MANAGER: u32 = 11;
/// Double buffering: with frame-callback pacing the host releases the
/// previous buffer long before the next commit, so a third copy of the
/// output would only cost memory.
const BUFFER_COUNT: usize = 2;

struct Buffer {
    id: u32,
    mapping: Mapping,
    busy: bool,
    width: u32,
    height: u32,
    last_presented: u64,
}

pub struct NestedBackend {
    connection: Connection,
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    buffers: Vec<Buffer>,
    events: VecDeque<InputEvent>,
    started: Instant,
    configured: bool,
    /// `--fixed-size`: the output keeps its size whatever the host
    /// configures (a tiling host would otherwise resize captures).
    fixed_size: bool,
    next_id: u32,
    pointer: Option<u32>,
    keyboard: Option<u32>,
    host_keymap: Option<Keymap>,
    frame_callback: Option<u32>,
    /// Damage of a frame drawn while the host held every buffer. It is
    /// sent when the host releases one (read in the poll set);
    /// `frame_pending` holds rendering until then.
    held_damage: Option<Vec<Rect>>,
    fullscreen: bool,
    inhibit_manager: bool,
    inhibitor: Option<u32>,
    shortcut_capture: bool,
    shortcut_state: ShortcutState,
    inhibition_active: bool,
    output_id: Option<u32>,
    output_scale: u32,
    size_path: Option<PathBuf>,
    frame_number: u64,
    /// Prints `host-ping` per host `xdg_wm_base.ping`, so idle checks can
    /// tell host-driven wakeups from Crystal's own.
    log_host_pings: bool,
    damage_history: VecDeque<(u64, Vec<Rect>)>,
    last_buffer_age: u32,
    /// The host pointer's last position, to report motion as
    /// [`InputEvent::PointerDelta`] too.
    host_pointer: (f64, f64),
    /// The host's `axis_source`, `axis_value120` (vertical, horizontal),
    /// and `axis_relative_direction` for the scroll in this frame.
    host_axis: (ScrollSource, (i32, i32), bool),
}

impl Drop for NestedBackend {
    fn drop(&mut self) {
        if let Some(path) = self.size_path.as_deref()
            && let Err(error) = save_nested_size(path, self.width, self.height)
        {
            eprintln!("could not save nested window size: {error}");
        }
    }
}

#[derive(Default)]
struct ShortcutState {
    control: bool,
    alt: bool,
    capture_chord_g: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum ShortcutKey {
    ToggleCapture,
    Forward(u32),
}

impl ShortcutState {
    /// Right Alt is forwarded as itself: `right_alt_super` decides whether
    /// it acts as Super, as on a VT, so AltGr keeps typing on layouts that
    /// use it.
    fn key(&mut self, key: u32, pressed: bool) -> ShortcutKey {
        match key {
            29 | 97 => self.control = pressed,
            56 => self.alt = pressed,
            _ => {}
        }
        if key == 34 && pressed && self.control && self.alt {
            self.capture_chord_g = true;
            ShortcutKey::ToggleCapture
        } else if key == 34 && !pressed && self.capture_chord_g {
            self.capture_chord_g = false;
            ShortcutKey::ToggleCapture
        } else {
            ShortcutKey::Forward(key)
        }
    }

    fn reset(&mut self) {
        self.control = false;
        self.alt = false;
        self.capture_chord_g = false;
    }
}

impl NestedBackend {
    pub fn connect(width: u32, height: u32) -> io::Result<Self> {
        Self::connect_with_options(width, height, false)
    }

    pub fn connect_with_options(width: u32, height: u32, fixed_size: bool) -> io::Result<Self> {
        Self::connect_with_persistence(width, height, fixed_size, !fixed_size)
    }

    pub fn connect_with_persistence(
        mut width: u32,
        mut height: u32,
        fixed_size: bool,
        restore_size: bool,
    ) -> io::Result<Self> {
        let size_path = restore_size.then(nested_size_path).transpose()?;
        if let Some(saved) = size_path
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|value| parse_saved_size(&value))
        {
            (width, height) = saved;
        }
        let runtime = crystal_sys::dirs::runtime_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
        let display = std::env::var_os("WAYLAND_DISPLAY")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "WAYLAND_DISPLAY is unset"))?;
        if display.to_string_lossy().contains('/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "WAYLAND_DISPLAY must be a display name",
            ));
        }
        let mut path = runtime;
        path.push(display);
        let mut connection = Connection::connect(&path)?;
        connection.mark_outer();
        for (id, interface) in [
            (DISPLAY, "wl_display"),
            (REGISTRY, "wl_registry"),
            (SYNC, "wl_callback"),
        ] {
            connection.register_interface(id, interface);
        }
        connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
        connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
        let mut globals = HashMap::new();
        loop {
            let msg = connection.receive()?;
            if msg.sender_id == REGISTRY && msg.opcode == 0 {
                let mut r = Reader::new(&msg.body);
                let name = r.uint()?;
                let interface = r.string()?.to_owned();
                let version = r.uint()?;
                globals.insert(interface, (name, version));
            } else if msg.sender_id == SYNC && msg.opcode == 0 {
                break;
            }
        }
        bind(&mut connection, &globals, "wl_compositor", 4, COMPOSITOR)?;
        connection.register_interface(COMPOSITOR, "wl_compositor");
        bind(&mut connection, &globals, "wl_shm", 1, SHM)?;
        connection.register_interface(SHM, "wl_shm");
        bind(&mut connection, &globals, "xdg_wm_base", 6, WM_BASE)?;
        connection.register_interface(WM_BASE, "xdg_wm_base");
        let has_seat = globals.contains_key("wl_seat");
        let has_output = globals.contains_key("wl_output");
        let has_inhibit =
            has_seat && globals.contains_key("zwp_keyboard_shortcuts_inhibit_manager_v1");
        connection.send(COMPOSITOR, 0, Arguments::new().new_id(SURFACE))?;
        connection.register_interface(SURFACE, "wl_surface");
        connection.send(
            WM_BASE,
            2,
            Arguments::new().new_id(XDG_SURFACE).object(SURFACE),
        )?;
        connection.register_interface(XDG_SURFACE, "xdg_surface");
        connection.send(XDG_SURFACE, 1, Arguments::new().new_id(TOPLEVEL))?;
        connection.register_interface(TOPLEVEL, "xdg_toplevel");
        if has_seat {
            bind(&mut connection, &globals, "wl_seat", 9, SEAT)?;
            connection.register_interface(SEAT, "wl_seat");
        }
        if has_inhibit {
            bind(
                &mut connection,
                &globals,
                "zwp_keyboard_shortcuts_inhibit_manager_v1",
                1,
                INHIBIT_MANAGER,
            )?;
            connection
                .register_interface(INHIBIT_MANAGER, "zwp_keyboard_shortcuts_inhibit_manager_v1");
        }
        // Wayland object IDs may not skip absent optional globals.
        let mut next_id = SEAT + u32::from(has_seat) + u32::from(has_inhibit);
        let output_id = if has_output {
            let id = next_id;
            next_id += 1;
            bind(&mut connection, &globals, "wl_output", 4, id)?;
            connection.register_interface(id, "wl_output");
            Some(id)
        } else {
            None
        };
        connection.send(
            TOPLEVEL,
            2,
            Arguments::new().string("Crystal Desktop — Nested"),
        )?;
        connection.send(TOPLEVEL, 3, Arguments::new().string("crystal-desktop"))?;
        if fixed_size {
            connection.send(
                TOPLEVEL,
                7,
                Arguments::new().int(width as i32).int(height as i32),
            )?;
            connection.send(
                TOPLEVEL,
                8,
                Arguments::new().int(width as i32).int(height as i32),
            )?;
        }
        connection.send(SURFACE, 6, Arguments::new())?;
        let mut backend = Self {
            connection,
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
            buffers: Vec::new(),
            events: VecDeque::new(),
            started: Instant::now(),
            configured: false,
            fixed_size,
            next_id,
            pointer: None,
            keyboard: None,
            host_keymap: None,
            frame_callback: None,
            held_damage: None,
            fullscreen: false,
            inhibit_manager: has_inhibit,
            inhibitor: None,
            shortcut_capture: false,
            shortcut_state: ShortcutState::default(),
            inhibition_active: false,
            output_id,
            output_scale: 1,
            size_path,
            frame_number: 0,
            log_host_pings: false,
            damage_history: VecDeque::new(),
            last_buffer_age: 0,
            host_pointer: (0.0, 0.0),
            host_axis: (ScrollSource::Wheel, (0, 0), false),
        };
        while !backend.configured {
            let message = backend.connection.receive()?;
            backend.handle_message(message)?;
        }
        backend.allocate_buffers()?;
        if has_seat {
            backend.initialize_input()?;
        }
        Ok(backend)
    }

    pub fn shortcut_inhibition_available(&self) -> bool {
        self.inhibit_manager
    }

    fn initialize_input(&mut self) -> io::Result<()> {
        let pointer = self.allocate_id();
        let keyboard = self.allocate_id();
        self.connection
            .send(SEAT, 0, Arguments::new().new_id(pointer))?;
        self.connection.register_interface(pointer, "wl_pointer");
        self.connection
            .send(SEAT, 1, Arguments::new().new_id(keyboard))?;
        self.connection.register_interface(keyboard, "wl_keyboard");
        self.connection.register_fd_event(keyboard, 0, 1);
        self.pointer = Some(pointer);
        self.keyboard = Some(keyboard);
        Ok(())
    }

    fn set_shortcut_capture(&mut self, enabled: bool) -> io::Result<()> {
        self.shortcut_capture = enabled;
        if enabled && self.inhibit_manager && self.inhibitor.is_none() {
            let inhibitor = self.allocate_id();
            self.connection.send(
                INHIBIT_MANAGER,
                1,
                Arguments::new()
                    .new_id(inhibitor)
                    .object(SURFACE)
                    .object(SEAT),
            )?;
            self.connection
                .register_interface(inhibitor, "zwp_keyboard_shortcuts_inhibitor_v1");
            self.inhibitor = Some(inhibitor);
        } else if !enabled && let Some(inhibitor) = self.inhibitor.take() {
            self.connection.send(inhibitor, 0, Arguments::new())?;
            self.connection.unregister_interface(inhibitor);
            self.inhibition_active = false;
        }
        Ok(())
    }

    fn allocate_buffers(&mut self) -> io::Result<()> {
        let stride = self
            .width
            .checked_mul(4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "stride overflow"))?;
        let size = stride
            .checked_mul(self.height)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "buffer overflow"))?;
        for _ in 0..BUFFER_COUNT {
            let file = memfd("crystal-nested-buffer")?;
            file.set_len(size as u64)?;
            let mapping = Mapping::new(file.as_fd(), size as usize, 0)?;
            let pool = self.allocate_id();
            let id = self.allocate_id();
            self.connection.register_interface(pool, "wl_shm_pool");
            self.connection.register_interface(id, "wl_buffer");
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool).int(size as i32),
                file.as_fd(),
            )?;
            if let Err(send_error) = self.connection.send(
                pool,
                0,
                Arguments::new()
                    .new_id(id)
                    .int(0)
                    .int(self.width as i32)
                    .int(self.height as i32)
                    .int(stride as i32)
                    .uint(1),
            ) {
                if let Ok(message) = self.connection.receive()
                    && message.sender_id == DISPLAY
                    && message.opcode == 0
                {
                    return Err(display_error(&message.body));
                }
                return Err(send_error);
            }
            self.connection.send(pool, 1, Arguments::new())?;
            self.connection.unregister_interface(pool);
            self.buffers.push(Buffer {
                id,
                mapping,
                busy: false,
                width: self.width,
                height: self.height,
                last_presented: 0,
            });
        }
        let buffer_sync = self.allocate_id();
        self.connection
            .register_interface(buffer_sync, "wl_callback");
        self.connection
            .send(DISPLAY, 0, Arguments::new().new_id(buffer_sync))?;
        loop {
            let msg = self.connection.receive()?;
            if msg.sender_id == buffer_sync && msg.opcode == 0 {
                self.connection.unregister_interface(buffer_sync);
                break;
            }
            self.handle_message(msg)?;
        }
        Ok(())
    }

    fn allocate_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("Wayland object ID exhaustion");
        id
    }

    fn handle_message(&mut self, mut msg: crystal_wayland::Message) -> io::Result<()> {
        if self.handle_input(&mut msg)? {
            return Ok(());
        }
        match (msg.sender_id, msg.opcode) {
            (DISPLAY, 0) => return Err(display_error(&msg.body)),
            (WM_BASE, 0) => {
                if self.log_host_pings {
                    println!("host-ping");
                }
                let mut r = Reader::new(&msg.body);
                self.connection
                    .send(WM_BASE, 3, Arguments::new().uint(r.uint()?))?;
            }
            (XDG_SURFACE, 0) => {
                let mut r = Reader::new(&msg.body);
                self.connection
                    .send(XDG_SURFACE, 4, Arguments::new().uint(r.uint()?))?;
                self.configured = true;
            }
            (TOPLEVEL, 0) => {
                let mut r = Reader::new(&msg.body);
                let w = r.int()?;
                let h = r.int()?;
                if !self.fixed_size
                    && w > 0
                    && h > 0
                    && (w as u32, h as u32) != (self.width, self.height)
                {
                    self.width = w as u32;
                    self.height = h as u32;
                    self.pixels
                        .resize(self.width as usize * self.height as usize, 0);
                }
            }
            (TOPLEVEL, 1) => self.events.push_back(InputEvent::Close),
            (id, 3) if Some(id) == self.output_id => {
                self.output_scale = decode_output_scale(&msg.body)?;
            }
            (id, 0) if Some(id) == self.frame_callback => {
                self.connection.unregister_interface(id);
                self.frame_callback = None;
            }
            (id, 0) => {
                if let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == id) {
                    buffer.busy = false;
                    if let Some(held) = self.held_damage.take() {
                        self.present(&held, Duration::ZERO)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_input(&mut self, msg: &mut crystal_wayland::Message) -> io::Result<bool> {
        let id = msg.sender_id;
        if Some(id) == self.inhibitor {
            match msg.opcode {
                0 => self.inhibition_active = true,
                1 => self.inhibition_active = false,
                _ => {}
            }
            return Ok(true);
        }
        if Some(id) == self.pointer {
            let mut reader = Reader::new(&msg.body);
            match msg.opcode {
                0 => {
                    let serial = reader.uint()?;
                    let _surface = reader.uint()?;
                    let x = fixed(reader.int()?);
                    let y = fixed(reader.int()?);
                    self.connection.send(
                        id,
                        0,
                        Arguments::new().uint(serial).object(0).int(0).int(0),
                    )?;
                    self.host_pointer = (x, y);
                    self.events.push_back(InputEvent::PointerMotion { x, y });
                }
                2 => {
                    let _time = reader.uint()?;
                    let x = fixed(reader.int()?);
                    let y = fixed(reader.int()?);
                    let (dx, dy) = (x - self.host_pointer.0, y - self.host_pointer.1);
                    self.host_pointer = (x, y);
                    self.events.push_back(InputEvent::PointerDelta {
                        dx,
                        dy,
                        unaccel_dx: dx,
                        unaccel_dy: dy,
                    });
                    self.events.push_back(InputEvent::PointerMotion { x, y });
                }
                3 => {
                    let _serial = reader.uint()?;
                    let _time = reader.uint()?;
                    self.events.push_back(InputEvent::PointerButton {
                        button: reader.uint()?,
                        pressed: reader.uint()? == 1,
                    });
                }
                4 => {
                    let _time = reader.uint()?;
                    let axis = reader.uint()?;
                    let value = fixed(reader.int()?);
                    let (source, v120, inverted) = self.host_axis;
                    let v120 = if axis == 0 { v120.0 } else { v120.1 };
                    self.events.push_back(InputEvent::PointerAxis {
                        axis,
                        value,
                        source,
                        // A host older than value120 sends whole clicks.
                        v120: if v120 == 0 && source == ScrollSource::Wheel {
                            (value.signum() * 120.0) as i32
                        } else {
                            v120
                        },
                        inverted,
                    });
                }
                // frame: the axis details describe only this frame.
                5 => self.host_axis = (ScrollSource::Wheel, (0, 0), false),
                6 => {
                    self.host_axis.0 = match reader.uint()? {
                        1 => ScrollSource::Finger,
                        2 => ScrollSource::Continuous,
                        3 => ScrollSource::WheelTilt,
                        _ => ScrollSource::Wheel,
                    };
                }
                7 => {
                    let _time = reader.uint()?;
                    let axis = reader.uint()?;
                    self.events.push_back(InputEvent::PointerAxisStop { axis });
                }
                9 => {
                    let axis = reader.uint()?;
                    let v120 = reader.int()?;
                    if axis == 0 {
                        self.host_axis.1.0 = v120;
                    } else {
                        self.host_axis.1.1 = v120;
                    }
                }
                10 => {
                    let _axis = reader.uint()?;
                    self.host_axis.2 = reader.uint()? == 1;
                }
                _ => {}
            }
            return Ok(true);
        }
        if Some(id) == self.keyboard {
            let mut reader = Reader::new(&msg.body);
            match msg.opcode {
                0 => {
                    let format = reader.uint()?;
                    let size = reader.uint()?;
                    let fd = msg.fds.pop().ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "wl_keyboard.keymap lacked its fd",
                        )
                    })?;
                    self.host_keymap = Some(Keymap { format, fd, size });
                }
                1 => self.events.push_back(InputEvent::Focus(true)),
                2 => {
                    self.shortcut_state.reset();
                    self.set_shortcut_capture(false)?;
                    self.events.push_back(InputEvent::Focus(false));
                }
                3 => {
                    let _serial = reader.uint()?;
                    let _time = reader.uint()?;
                    let key = reader.uint()?;
                    let pressed = reader.uint()? == 1;
                    match self.shortcut_state.key(key, pressed) {
                        ShortcutKey::ToggleCapture if pressed => {
                            self.set_shortcut_capture(!self.shortcut_capture)?;
                        }
                        ShortcutKey::ToggleCapture => {}
                        ShortcutKey::Forward(key) => {
                            self.events.push_back(InputEvent::Key { key, pressed });
                        }
                    }
                }
                4 => {
                    let _serial = reader.uint()?;
                    self.events.push_back(InputEvent::Modifiers {
                        depressed: reader.uint()?,
                        latched: reader.uint()?,
                        locked: reader.uint()?,
                        group: reader.uint()?,
                    });
                }
                5 => self.events.push_back(InputEvent::RepeatInfo {
                    rate: reader.int()?,
                    delay_ms: reader.int()?,
                }),
                _ => {}
            }
            return Ok(true);
        }
        Ok(false)
    }
}

impl Backend for NestedBackend {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn resize(&mut self, width: u32, height: u32) -> io::Result<()> {
        self.width = width;
        self.height = height;
        self.pixels.resize(width as usize * height as usize, 0);
        Ok(())
    }
    fn framebuffer(&mut self) -> &mut [u32] {
        &mut self.pixels
    }
    fn present(&mut self, damage: &[Rect], _: Duration) -> io::Result<()> {
        self.retire_old_buffers()?;
        if !self
            .buffers
            .iter()
            .any(|b| b.width == self.width && b.height == self.height)
        {
            self.allocate_buffers()?;
        }
        // Never wait for the host here: a host that keeps both buffers
        // would stall the compositor outside its poll set.
        let Some(index) = self
            .buffers
            .iter()
            .position(|b| !b.busy && b.width == self.width && b.height == self.height)
        else {
            let held = self.held_damage.get_or_insert_with(Vec::new);
            held.extend_from_slice(damage);
            if held.len() > 16 {
                held.clear();
                held.push(Rect {
                    x: 0,
                    y: 0,
                    width: self.width,
                    height: self.height,
                });
            }
            return Ok(());
        };
        self.frame_number = self.frame_number.saturating_add(1);
        let previous_frame = self.buffers[index].last_presented;
        self.last_buffer_age = if previous_frame == 0 {
            0
        } else {
            self.frame_number
                .saturating_sub(previous_frame)
                .min(u64::from(u32::MAX)) as u32
        };
        let copy_damage = accumulated_damage(
            previous_frame,
            self.frame_number,
            damage,
            &self.damage_history,
            self.width,
            self.height,
        );
        self.buffers[index].last_presented = self.frame_number;
        let buffer = &mut self.buffers[index];
        copy_rectangles(&mut buffer.mapping, &self.pixels, self.width, &copy_damage);
        buffer.busy = true;
        self.connection
            .send(SURFACE, 1, Arguments::new().object(buffer.id).int(0).int(0))?;
        for rect in &copy_damage {
            self.connection.send(
                SURFACE,
                9,
                Arguments::new()
                    .int(rect.x)
                    .int(rect.y)
                    .int(rect.width as i32)
                    .int(rect.height as i32),
            )?;
        }
        // The host signals this callback when it is ready for the next frame;
        // until then `frame_pending` holds rendering, so a hidden or idle
        // window costs no CPU.
        let callback = self.allocate_id();
        self.connection.register_interface(callback, "wl_callback");
        self.connection
            .send(SURFACE, 3, Arguments::new().new_id(callback))?;
        self.connection.send(SURFACE, 6, Arguments::new())?;
        self.frame_callback = Some(callback);
        self.damage_history
            .push_back((self.frame_number, damage.to_vec()));
        while self.damage_history.len() > 16 {
            self.damage_history.pop_front();
        }
        Ok(())
    }
    fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
        while self.events.is_empty() {
            let Some(message) = self.connection.try_receive()? else {
                break;
            };
            self.handle_message(message)?;
        }
        Ok(self.events.pop_front())
    }
    fn wait_fds(&self) -> Vec<BorrowedFd<'_>> {
        vec![self.connection.as_fd()]
    }
    fn has_buffered_work(&self) -> bool {
        !self.events.is_empty() || self.connection.has_buffered_message()
    }
    fn frame_pending(&self) -> bool {
        self.frame_callback.is_some() || self.held_damage.is_some()
    }
    fn take_keymap(&mut self) -> Option<Keymap> {
        self.host_keymap.take()
    }
    fn owns_window_keys(&self) -> bool {
        true
    }
    fn toggle_fullscreen(&mut self) -> io::Result<()> {
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            self.connection
                .send(TOPLEVEL, 11, Arguments::new().object(0))
        } else {
            self.connection.send(TOPLEVEL, 12, Arguments::new())
        }
    }
    fn scale(&self) -> u32 {
        self.output_scale
    }
    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }
    fn buffer_age(&self) -> u32 {
        self.last_buffer_age
    }
}

impl NestedBackend {
    pub fn set_log_host_pings(&mut self, enabled: bool) {
        self.log_host_pings = enabled;
    }

    fn retire_old_buffers(&mut self) -> io::Result<()> {
        let mut index = 0;
        while index < self.buffers.len() {
            let old = self.buffers[index].width != self.width
                || self.buffers[index].height != self.height;
            if old && !self.buffers[index].busy {
                let buffer = self.buffers.remove(index);
                self.connection.send(buffer.id, 0, Arguments::new())?;
                self.connection.unregister_interface(buffer.id);
            } else {
                index += 1;
            }
        }
        Ok(())
    }
}

fn accumulated_damage(
    previous_frame: u64,
    current_frame: u64,
    current: &[Rect],
    history: &VecDeque<(u64, Vec<Rect>)>,
    width: u32,
    height: u32,
) -> Vec<Rect> {
    let bounds = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    if previous_frame == 0 {
        return vec![bounds];
    }
    let prior = history
        .iter()
        .filter(|(frame, _)| *frame > previous_frame)
        .collect::<Vec<_>>();
    if current_frame > previous_frame.saturating_add(1)
        && prior
            .first()
            .is_none_or(|(frame, _)| *frame != previous_frame.saturating_add(1))
    {
        return vec![bounds];
    }
    prior
        .into_iter()
        .flat_map(|(_, rectangles)| rectangles.iter())
        .chain(current)
        .filter_map(|rect| rect.intersect(bounds))
        .collect()
}

fn copy_rectangles(mapping: &mut Mapping, pixels: &[u32], framebuffer_width: u32, damage: &[Rect]) {
    let bytes = mapping.bytes_mut();
    for rect in damage {
        for y in rect.y as usize..(rect.y as usize + rect.height as usize) {
            let start = y * framebuffer_width as usize + rect.x as usize;
            let row = &pixels[start..start + rect.width as usize];
            for (target, pixel) in bytes[start * 4..(start + row.len()) * 4]
                .chunks_exact_mut(4)
                .zip(row)
            {
                target.copy_from_slice(&pixel.to_ne_bytes());
            }
        }
    }
}

fn fixed(value: i32) -> f64 {
    f64::from(value) / 256.0
}

fn decode_output_scale(body: &[u8]) -> io::Result<u32> {
    let scale = Reader::new(body).int()?;
    u32::try_from(scale)
        .ok()
        .filter(|scale| *scale > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid wl_output scale"))
}

fn nested_size_path() -> io::Result<PathBuf> {
    let mut path = crystal_sys::dirs::state_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is unset"))?;
    path.push("crystal/nested-size");
    Ok(path)
}

fn parse_saved_size(value: &str) -> Option<(u32, u32)> {
    let (width, height) = value.trim().split_once('x')?;
    let size = (width.parse().ok()?, height.parse().ok()?);
    (size.0 >= 320 && size.1 >= 240 && size.0 <= 16_384 && size.1 <= 16_384).then_some(size)
}

fn save_nested_size(path: &std::path::Path, width: u32, height: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "size path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".nested-size-{}.tmp", std::process::id()));
    std::fs::write(&temporary, format!("{width}x{height}\n"))?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn bind(
    connection: &mut Connection,
    globals: &HashMap<String, (u32, u32)>,
    interface: &str,
    wanted: u32,
    id: u32,
) -> io::Result<()> {
    let &(name, offered) = globals.get(interface).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("host does not advertise {interface}"),
        )
    })?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(name)
            .string(interface)
            .uint(offered.min(wanted))
            .new_id(id),
    )
}

fn display_error(body: &[u8]) -> io::Error {
    let mut reader = Reader::new(body);
    let object = reader.uint().unwrap_or(0);
    let code = reader.uint().unwrap_or(0);
    let message = reader.string().unwrap_or("invalid error event");
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("outer Wayland protocol error: object={object} code={code}: {message}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_chord_is_consumed_and_right_alt_stays_itself() {
        let mut state = ShortcutState::default();
        assert_eq!(state.key(29, true), ShortcutKey::Forward(29));
        assert_eq!(state.key(56, true), ShortcutKey::Forward(56));
        assert_eq!(state.key(34, true), ShortcutKey::ToggleCapture);
        assert_eq!(state.key(34, false), ShortcutKey::ToggleCapture);
        assert_eq!(state.key(100, true), ShortcutKey::Forward(100));
        assert_eq!(state.key(100, false), ShortcutKey::Forward(100));
    }

    #[test]
    fn focus_reset_prevents_stale_capture_chords() {
        let mut state = ShortcutState::default();
        state.key(29, true);
        state.key(56, true);
        state.reset();
        assert_eq!(state.key(34, true), ShortcutKey::Forward(34));
    }

    #[test]
    fn buffer_damage_accumulates_every_frame_since_last_use() {
        let first = Rect {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        };
        let second = Rect {
            x: 7,
            y: 8,
            width: 9,
            height: 10,
        };
        let history = VecDeque::from([(4, vec![first]), (5, vec![second])]);
        let current = Rect {
            x: 20,
            y: 21,
            width: 2,
            height: 2,
        };
        assert_eq!(
            accumulated_damage(3, 6, &[current], &history, 100, 100),
            vec![first, second, current]
        );
        assert_eq!(
            accumulated_damage(0, 6, &[current], &history, 100, 80),
            vec![Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 80
            }]
        );
        assert_eq!(
            accumulated_damage(2, 6, &[current], &history, 100, 80),
            vec![Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 80
            }]
        );
    }

    #[test]
    fn output_scale_must_be_positive() {
        assert_eq!(decode_output_scale(&2_i32.to_ne_bytes()).unwrap(), 2);
        assert!(decode_output_scale(&0_i32.to_ne_bytes()).is_err());
        assert!(decode_output_scale(&(-1_i32).to_ne_bytes()).is_err());
    }

    #[test]
    fn saved_development_size_is_bounded_and_strict() {
        assert_eq!(parse_saved_size("1280x720\n"), Some((1280, 720)));
        assert_eq!(parse_saved_size("319x720"), None);
        assert_eq!(parse_saved_size("1280x0"), None);
        assert_eq!(parse_saved_size("1280 x 720"), None);
        assert_eq!(parse_saved_size("999999x720"), None);
    }
}
