//! `crystal-ime`'s Wayland connection: the one the compositor made for it
//! (descriptor `CRYSTAL_IME_FD`), the only one offered
//! `zwp_input_method_manager_v2` and `zwp_virtual_keyboard_manager_v1`.

use crystal_renderer::{GlassRegion, ThemeWire, Tokens};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::fs::FileExt;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::fs::File;
use std::io;

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const COMPOSITOR: u32 = 4;
const SHM: u32 = 5;
const SEAT: u32 = 6;
const METHOD_MANAGER: u32 = 7;
const KEYBOARD_MANAGER: u32 = 8;
const METHOD: u32 = 9;
const THEME: u32 = 10;
const GLASS: u32 = 11;
const VIEWPORTER: u32 = 12;
const FRACTIONAL: u32 = 13;
const POINTER: u32 = 14;
const VIRTUAL_KEYBOARD: u32 = 15;
const FIRST_DYNAMIC: u32 = 32;

const WL_SHM_FORMAT_ARGB8888: u32 = 0;
const KEYMAP_FORMAT_XKB_V1: u32 = 1;
const MAX_KEYMAP: usize = 1 << 20;

/// What the compositor said.
#[derive(Clone, Debug, PartialEq)]
pub enum WlEvent {
    Activate,
    Deactivate,
    Surrounding {
        text: String,
        cursor: u32,
        anchor: u32,
    },
    ContentType {
        hint: u32,
        purpose: u32,
    },
    Done,
    /// Another input method serves the seat.
    Unavailable,
    Keymap(String),
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers([u32; 4]),
    Repeat {
        rate: i32,
        delay: i32,
    },
    /// The text cursor in popup coordinates.
    CursorRect {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Theme(Tokens),
    /// The popup's preferred scale, in 120ths.
    Scale(u32),
    PointerEnter {
        x: f32,
        y: f32,
    },
    PointerLeave,
    PointerMotion {
        x: f32,
        y: f32,
    },
    PointerButton {
        pressed: bool,
    },
    PointerScroll {
        delta: f32,
    },
    BufferReleased,
}

/// The popup's surface and its pixel buffer.
struct Popup {
    surface: u32,
    role: u32,
    viewport: Option<u32>,
    fractional: Option<u32>,
    buffer: Option<ShmBuffer>,
}

/// One SHM buffer filled in place.
struct ShmBuffer {
    pool: u32,
    buffer: u32,
    width: u32,
    height: u32,
    mapping: crystal_sys::shm::Mapping,
    _file: File,
    busy: bool,
}

pub struct Wl {
    connection: Connection,
    /// Events read during the initial round trip.
    initial: Vec<WlEvent>,
    next_id: u32,
    globals: HashMap<String, (u32, u32)>,
    grab: Option<u32>,
    popup: Option<Popup>,
    virtual_keyboard: bool,
}

fn fixed(value: i32) -> f32 {
    value as f32 / 256.0
}

impl Wl {
    /// Connects over the descriptor the compositor passed, binds the input
    /// method, and reads the initial state.
    pub fn connect(stream: crystal_sys::net::UnixStream) -> io::Result<Self> {
        let mut connection = Connection::from_stream(stream)?;
        connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
        connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
        let mut globals = HashMap::new();
        loop {
            let message = connection.receive()?;
            match (message.sender_id, message.opcode) {
                (REGISTRY, 0) => {
                    let mut reader = Reader::new(&message.body);
                    let name = reader.uint()?;
                    let interface = reader.string()?.to_owned();
                    let version = reader.uint()?;
                    globals.insert(interface, (name, version));
                }
                (SYNC, 0) => break,
                (DISPLAY, 0) => return Err(io::Error::other("the compositor refused the client")),
                _ => {}
            }
        }
        let mut wl = Self {
            connection,
            initial: Vec::new(),
            next_id: FIRST_DYNAMIC,
            globals,
            grab: None,
            popup: None,
            virtual_keyboard: false,
        };
        for (interface, version, id) in [
            ("zwp_input_method_manager_v2", 1, METHOD_MANAGER),
            ("wl_seat", 5, SEAT),
            ("wl_compositor", 4, COMPOSITOR),
            ("wl_shm", 1, SHM),
        ] {
            if !wl.bind(interface, version, id)? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("the compositor offers no {interface} to this connection"),
                ));
            }
        }
        wl.bind("zwp_virtual_keyboard_manager_v1", 1, KEYBOARD_MANAGER)?;
        wl.bind("crystal_theme_v1", 1, THEME)?;
        wl.bind("crystal_glass_v1", 1, GLASS)?;
        wl.bind("wp_viewporter", 1, VIEWPORTER)?;
        wl.bind("wp_fractional_scale_manager_v1", 1, FRACTIONAL)?;
        wl.connection
            .send(SEAT, 0, Arguments::new().new_id(POINTER))?;
        wl.connection.send(
            METHOD_MANAGER,
            0,
            Arguments::new().object(SEAT).new_id(METHOD),
        )?;
        if wl.globals.contains_key("zwp_virtual_keyboard_manager_v1") {
            wl.connection.send(
                KEYBOARD_MANAGER,
                0,
                Arguments::new().object(SEAT).new_id(VIRTUAL_KEYBOARD),
            )?;
            wl.connection.register_fd_event(VIRTUAL_KEYBOARD, 0, 1);
        }
        // Read what the input method is told at once (an active field).
        let sync = wl.allocate();
        wl.connection
            .send(DISPLAY, 0, Arguments::new().new_id(sync))?;
        loop {
            let message = wl.connection.receive()?;
            if (message.sender_id, message.opcode) == (sync, 0) {
                break;
            }
            if let Some(event) = wl.decode(message)? {
                wl.initial.push(event);
            }
        }
        wl.connection.set_nonblocking(true)?;
        Ok(wl)
    }

    fn bind(&mut self, interface: &str, version: u32, id: u32) -> io::Result<bool> {
        let Some(&(name, offered)) = self.globals.get(interface) else {
            return Ok(false);
        };
        self.connection.send(
            REGISTRY,
            0,
            Arguments::new()
                .uint(name)
                .string(interface)
                .uint(version.min(offered))
                .new_id(id),
        )?;
        Ok(true)
    }

    fn allocate(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.connection.as_fd()
    }

    /// Reads the events the socket holds now.
    pub fn read(&mut self) -> io::Result<Vec<WlEvent>> {
        let mut events = std::mem::take(&mut self.initial);
        loop {
            let message = match self.connection.receive() {
                Ok(message) => message,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(events),
                Err(error) => return Err(error),
            };
            if let Some(event) = self.decode(message)? {
                events.push(event);
            }
        }
    }

    fn decode(&mut self, mut message: Message) -> io::Result<Option<WlEvent>> {
        let mut reader = Reader::new(&message.body);
        let sender = message.sender_id;
        let popup_surface = self.popup.as_ref().map(|p| p.surface);
        let event = match (sender, message.opcode) {
            (DISPLAY, 0) => {
                let _object = reader.uint()?;
                let _code = reader.uint()?;
                return Err(io::Error::other(format!(
                    "Wayland error: {}",
                    reader.string()?
                )));
            }
            (METHOD, 0) => WlEvent::Activate,
            (METHOD, 1) => WlEvent::Deactivate,
            (METHOD, 2) => WlEvent::Surrounding {
                text: reader.string()?.to_owned(),
                cursor: reader.uint()?,
                anchor: reader.uint()?,
            },
            (METHOD, 4) => WlEvent::ContentType {
                hint: reader.uint()?,
                purpose: reader.uint()?,
            },
            (METHOD, 5) => WlEvent::Done,
            (METHOD, 6) => WlEvent::Unavailable,
            (THEME, 0) => {
                let wire = ThemeWire {
                    side: reader.uint()?,
                    k: reader.uint()?,
                    luma: reader.uint()?,
                    accent: reader.uint()?,
                    flags: reader.uint()?,
                };
                match wire.to_tokens() {
                    Some(tokens) => WlEvent::Theme(tokens),
                    None => return Ok(None),
                }
            }
            (POINTER, 0) => {
                let _serial = reader.uint()?;
                let surface = reader.uint()?;
                if Some(surface) != popup_surface {
                    return Ok(None);
                }
                WlEvent::PointerEnter {
                    x: fixed(reader.int()?),
                    y: fixed(reader.int()?),
                }
            }
            (POINTER, 1) => WlEvent::PointerLeave,
            (POINTER, 2) => {
                let _time = reader.uint()?;
                WlEvent::PointerMotion {
                    x: fixed(reader.int()?),
                    y: fixed(reader.int()?),
                }
            }
            (POINTER, 3) => {
                let _serial = reader.uint()?;
                let _time = reader.uint()?;
                // Only the primary button picks.
                if reader.uint()? != 0x110 {
                    return Ok(None);
                }
                WlEvent::PointerButton {
                    pressed: reader.uint()? == 1,
                }
            }
            (POINTER, 4) => {
                let _time = reader.uint()?;
                if reader.uint()? != 0 {
                    return Ok(None);
                }
                WlEvent::PointerScroll {
                    delta: fixed(reader.int()?),
                }
            }
            (id, 0) if Some(id) == self.grab => {
                let format = reader.uint()?;
                let size = reader.uint()? as usize;
                let Some(fd) = message.fds.pop() else {
                    return Ok(None);
                };
                match read_keymap(fd, format, size) {
                    Some(text) => WlEvent::Keymap(text),
                    None => return Ok(None),
                }
            }
            (id, 1) if Some(id) == self.grab => {
                let _serial = reader.uint()?;
                let _time = reader.uint()?;
                WlEvent::Key {
                    key: reader.uint()?,
                    pressed: reader.uint()? == 1,
                }
            }
            (id, 2) if Some(id) == self.grab => {
                let _serial = reader.uint()?;
                WlEvent::Modifiers([
                    reader.uint()?,
                    reader.uint()?,
                    reader.uint()?,
                    reader.uint()?,
                ])
            }
            (id, 3) if Some(id) == self.grab => WlEvent::Repeat {
                rate: reader.int()?,
                delay: reader.int()?,
            },
            (id, 0) if self.popup.as_ref().is_some_and(|p| p.role == id) => WlEvent::CursorRect {
                x: reader.int()?,
                y: reader.int()?,
                width: reader.int()?,
                height: reader.int()?,
            },
            (id, 0) if self.popup.as_ref().and_then(|p| p.fractional) == Some(id) => {
                WlEvent::Scale(reader.uint()?)
            }
            (id, 0)
                if self
                    .popup
                    .as_ref()
                    .and_then(|p| p.buffer.as_ref())
                    .is_some_and(|b| b.buffer == id) =>
            {
                if let Some(buffer) = self.popup.as_mut().and_then(|p| p.buffer.as_mut()) {
                    buffer.busy = false;
                }
                WlEvent::BufferReleased
            }
            // wl_display.delete_id, wl_shm formats, seat capabilities, ...
            _ => return Ok(None),
        };
        Ok(Some(event))
    }

    /// Takes the keyboard: keys typed into the active field come here.
    pub fn grab_keyboard(&mut self) -> io::Result<()> {
        if self.grab.is_some() {
            return Ok(());
        }
        let grab = self.allocate();
        self.connection
            .send(METHOD, 5, Arguments::new().new_id(grab))?;
        self.connection.register_fd_event(grab, 0, 1);
        self.grab = Some(grab);
        Ok(())
    }

    pub fn release_keyboard(&mut self) -> io::Result<()> {
        if let Some(grab) = self.grab.take() {
            self.connection.send(grab, 0, Arguments::new())?;
        }
        Ok(())
    }

    /// Sends the pending text changes, applied at once by the app.
    pub fn commit(
        &mut self,
        serial: u32,
        commit: Option<&str>,
        preedit: Option<(&str, i32, i32)>,
        delete: Option<(u32, u32)>,
    ) -> io::Result<()> {
        if let Some((before, after)) = delete {
            self.connection
                .send(METHOD, 2, Arguments::new().uint(before).uint(after))?;
        }
        if let Some(text) = commit {
            self.connection
                .send(METHOD, 0, Arguments::new().string(text))?;
        }
        if let Some((text, begin, end)) = preedit {
            self.connection
                .send(METHOD, 1, Arguments::new().string(text).int(begin).int(end))?;
        }
        self.connection
            .send(METHOD, 3, Arguments::new().uint(serial))
    }

    /// Hands the keymap the grab gave to the virtual keyboard, so forwarded
    /// keys mean what they meant.
    pub fn set_forward_keymap(&mut self, text: &str) -> io::Result<()> {
        if !self.globals.contains_key("zwp_virtual_keyboard_manager_v1") {
            return Ok(());
        }
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        let file = crystal_sys::shm::sealed_memfd("crystal-ime-keymap", &bytes)?;
        self.connection.send_fd(
            VIRTUAL_KEYBOARD,
            0,
            Arguments::new()
                .uint(KEYMAP_FORMAT_XKB_V1)
                .uint(bytes.len() as u32),
            file.as_fd(),
        )?;
        self.virtual_keyboard = true;
        Ok(())
    }

    /// Passes a key to the app.
    pub fn forward(&mut self, key: u32, pressed: bool) -> io::Result<()> {
        if !self.virtual_keyboard {
            return Ok(());
        }
        self.connection.send(
            VIRTUAL_KEYBOARD,
            1,
            Arguments::new().uint(0).uint(key).uint(u32::from(pressed)),
        )
    }

    pub fn has_popup(&self) -> bool {
        self.popup.is_some()
    }

    /// Creates the popup surface shown at the text cursor.
    pub fn open_popup(&mut self) -> io::Result<()> {
        if self.popup.is_some() {
            return Ok(());
        }
        let surface = self.allocate();
        self.connection
            .send(COMPOSITOR, 0, Arguments::new().new_id(surface))?;
        let role = self.allocate();
        self.connection
            .send(METHOD, 4, Arguments::new().new_id(role).object(surface))?;
        let viewport = if self.globals.contains_key("wp_viewporter") {
            let id = self.allocate();
            self.connection
                .send(VIEWPORTER, 1, Arguments::new().new_id(id).object(surface))?;
            Some(id)
        } else {
            None
        };
        let fractional = if self.globals.contains_key("wp_fractional_scale_manager_v1") {
            let id = self.allocate();
            self.connection
                .send(FRACTIONAL, 1, Arguments::new().new_id(id).object(surface))?;
            Some(id)
        } else {
            None
        };
        self.popup = Some(Popup {
            surface,
            role,
            viewport,
            fractional,
            buffer: None,
        });
        Ok(())
    }

    /// Destroys the popup and frees its buffer.
    pub fn close_popup(&mut self) -> io::Result<()> {
        let Some(popup) = self.popup.take() else {
            return Ok(());
        };
        if let Some(buffer) = popup.buffer {
            self.connection.send(buffer.buffer, 0, Arguments::new())?;
            self.connection.send(buffer.pool, 1, Arguments::new())?;
        }
        if let Some(id) = popup.fractional {
            self.connection.send(id, 0, Arguments::new())?;
        }
        if let Some(id) = popup.viewport {
            self.connection.send(id, 0, Arguments::new())?;
        }
        self.connection.send(popup.role, 0, Arguments::new())?;
        self.connection.send(popup.surface, 0, Arguments::new())
    }

    /// Whether the popup's buffer can be drawn into now.
    pub fn popup_ready(&self) -> bool {
        self.popup
            .as_ref()
            .is_some_and(|p| p.buffer.as_ref().is_none_or(|b| !b.busy))
    }

    /// Shows `pixels` (`width × height` physical pixels) at `logical`
    /// size, with `glass` behind them.
    pub fn show_popup(
        &mut self,
        width: u32,
        height: u32,
        logical: (u32, u32),
        pixels: &[u32],
        glass: &[GlassRegion],
    ) -> io::Result<()> {
        let Some(surface) = self.popup.as_ref().map(|p| p.surface) else {
            return Ok(());
        };
        let reuse = self
            .popup
            .as_ref()
            .and_then(|p| p.buffer.as_ref())
            .is_some_and(|b| (b.width, b.height) == (width, height));
        if !reuse {
            let old = self.popup.as_mut().and_then(|p| p.buffer.take());
            if let Some(old) = old {
                self.connection.send(old.buffer, 0, Arguments::new())?;
                self.connection.send(old.pool, 1, Arguments::new())?;
            }
            let size = (width as usize) * (height as usize) * 4;
            let file = crystal_sys::shm::memfd("crystal-ime-popup")?;
            file.set_len(size as u64)?;
            let mapping = crystal_sys::shm::Mapping::new(file.as_fd(), size, 0)?;
            let pool = self.allocate();
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool).int(size as i32),
                file.as_fd(),
            )?;
            let buffer = self.allocate();
            self.connection.send(
                pool,
                0,
                Arguments::new()
                    .new_id(buffer)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32)
                    .int(width as i32 * 4)
                    .uint(WL_SHM_FORMAT_ARGB8888),
            )?;
            if let Some(popup) = self.popup.as_mut() {
                popup.buffer = Some(ShmBuffer {
                    pool,
                    buffer,
                    width,
                    height,
                    mapping,
                    _file: file,
                    busy: false,
                });
            }
        }
        let Some(popup) = self.popup.as_mut() else {
            return Ok(());
        };
        let viewport = popup.viewport;
        let Some(buffer) = popup.buffer.as_mut() else {
            return Ok(());
        };
        for (target, pixel) in buffer.mapping.bytes_mut().chunks_exact_mut(4).zip(pixels) {
            target.copy_from_slice(&pixel.to_ne_bytes());
        }
        buffer.busy = true;
        let buffer_id = buffer.buffer;
        if self.globals.contains_key("crystal_glass_v1") {
            let encoded = GlassRegion::encode_slice(
                &glass[..glass.len().min(crystal_renderer::MAX_GLASS_REGIONS)],
            );
            self.connection
                .send(GLASS, 0, Arguments::new().object(surface).array(&encoded))?;
        }
        if let Some(viewport) = viewport {
            self.connection.send(
                viewport,
                2,
                Arguments::new()
                    .int(logical.0.max(1) as i32)
                    .int(logical.1.max(1) as i32),
            )?;
        }
        self.connection
            .send(surface, 1, Arguments::new().object(buffer_id).int(0).int(0))?;
        self.connection.send(
            surface,
            9,
            Arguments::new()
                .int(0)
                .int(0)
                .int(width as i32)
                .int(height as i32),
        )?;
        self.connection.send(surface, 6, Arguments::new())
    }
}

fn read_keymap(fd: OwnedFd, format: u32, size: usize) -> Option<String> {
    if format != KEYMAP_FORMAT_XKB_V1 || size == 0 || size > MAX_KEYMAP {
        return None;
    }
    let mut bytes = vec![0u8; size];
    File::from(fd).read_exact_at(&mut bytes, 0).ok()?;
    if let Some(nul) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul);
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
}
