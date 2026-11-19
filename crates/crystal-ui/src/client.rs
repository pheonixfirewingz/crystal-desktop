//! Small retained client foundation shared by Crystal's core applications.
pub use crystal_renderer::{GlassKind, GlassRegion, Rect, Side, Theme, Tokens, rgba};
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;

pub mod protocol {
    pub const CRYSTAL_THEME_VERSION: u32 = 1;
    pub const THEME_REQ_DESTROY: u16 = 0;
    pub const THEME_EVT_TOKENS: u16 = 0;
    pub const THEME_EVT_SURFACE_TOKENS: u16 = 1;
    pub const THEME_REQUESTS: &[(u16, &str)] = &[(THEME_REQ_DESTROY, "destroy")];
    pub const THEME_EVENTS: &[(u16, &str)] = &[
        (THEME_EVT_TOKENS, "tokens"),
        (THEME_EVT_SURFACE_TOKENS, "surface_tokens"),
    ];

    pub const CRYSTAL_GLASS_VERSION: u32 = 1;
    pub const GLASS_REQ_SET_REGIONS: u16 = 0;
    pub const GLASS_REQ_DESTROY: u16 = 1;
    pub const GLASS_REQUESTS: &[(u16, &str)] = &[
        (GLASS_REQ_SET_REGIONS, "set_regions"),
        (GLASS_REQ_DESTROY, "destroy"),
    ];
    pub const GLASS_EVENTS: &[(u16, &str)] = &[];
}

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const COMPOSITOR: u32 = 4;
const SHM: u32 = 5;
const WM_BASE: u32 = 6;
const SEAT: u32 = 7;
const POINTER: u32 = 8;
const KEYBOARD: u32 = 9;
const SURFACE: u32 = 10;
const XDG_SURFACE: u32 = 11;
const TOPLEVEL: u32 = 12;
const DATA_DEVICE_MANAGER: u32 = 13;
const DATA_DEVICE: u32 = 14;
const CRYSTAL_THEME: u32 = 15;
const CRYSTAL_GLASS: u32 = 16;
const FIRST_DYNAMIC_ID: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Configure {
        width: u32,
        height: u32,
    },
    Theme(Tokens),
    Close,
    PointerEnter {
        x: f64,
        y: f64,
        popup: Option<Popup>,
    },
    PointerLeave,
    PointerMotion {
        x: f64,
        y: f64,
        popup: Option<Popup>,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        popup: Option<Popup>,
    },
    PointerAxis {
        axis: u32,
        value: f64,
    },
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers {
        depressed: u32,
        locked: u32,
    },
    Frame,
    PopupConfigure {
        popup: Popup,
        width: u32,
        height: u32,
    },
    PopupDone {
        popup: Popup,
    },
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Popup(u32);

struct PopupState {
    surface: u32,
    xdg_surface: u32,
    width: u32,
    height: u32,
}

pub struct Window {
    connection: Connection,
    next_id: u32,
    buffers: HashSet<u32>,
    callbacks: HashSet<u32>,
    pending_size: (u32, u32),
    size: (u32, u32),
    data_device: bool,
    data_sources: HashMap<u32, Vec<u8>>,
    data_offers: HashMap<u32, Vec<String>>,
    selection_offer: Option<u32>,
    pending_paste: Option<PendingPaste>,
    last_serial: u32,
    popups: HashMap<u32, PopupState>,
    pointer_popup: Option<Popup>,
    crystal_theme: bool,
    crystal_glass: bool,
    tokens: Tokens,
}

struct PendingPaste {
    reader: File,
    bytes: Vec<u8>,
}

impl Window {
    pub fn connect(title: &str, initial_size: (u32, u32)) -> io::Result<Self> {
        Self::connect_with_app_id(title, title, initial_size)
    }

    /// Connect a window with a stable desktop identity used for dock grouping,
    /// icons and compositor decorations.
    pub fn connect_with_app_id(
        title: &str,
        app_id: &str,
        initial_size: (u32, u32),
    ) -> io::Result<Self> {
        let path = display_path()?;
        Self::connect_to_path(&path, title, app_id, initial_size)
    }

    fn connect_to_path(
        path: &std::path::Path,
        title: &str,
        app_id: &str,
        initial_size: (u32, u32),
    ) -> io::Result<Self> {
        let mut connection = Connection::connect(path)?;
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
                _ => {}
            }
        }
        bind(&mut connection, &globals, "wl_compositor", 4, COMPOSITOR)?;
        bind(&mut connection, &globals, "wl_shm", 1, SHM)?;
        bind(&mut connection, &globals, "xdg_wm_base", 6, WM_BASE)?;
        if globals.contains_key("wl_seat") {
            bind(&mut connection, &globals, "wl_seat", 7, SEAT)?;
            connection.send(SEAT, 0, Arguments::new().new_id(POINTER))?;
            connection.send(SEAT, 1, Arguments::new().new_id(KEYBOARD))?;
            connection.register_fd_event(KEYBOARD, 0, 1);
        }
        let data_device =
            globals.contains_key("wl_data_device_manager") && globals.contains_key("wl_seat");
        if data_device {
            bind(
                &mut connection,
                &globals,
                "wl_data_device_manager",
                3,
                DATA_DEVICE_MANAGER,
            )?;
            connection.send(
                DATA_DEVICE_MANAGER,
                1,
                Arguments::new().new_id(DATA_DEVICE).object(SEAT),
            )?;
        }
        let crystal_theme = globals.contains_key("crystal_theme_v1");
        if crystal_theme {
            bind(
                &mut connection,
                &globals,
                "crystal_theme_v1",
                protocol::CRYSTAL_THEME_VERSION,
                CRYSTAL_THEME,
            )?;
        }
        let crystal_glass = globals.contains_key("crystal_glass_v1");
        if crystal_glass {
            bind(
                &mut connection,
                &globals,
                "crystal_glass_v1",
                protocol::CRYSTAL_GLASS_VERSION,
                CRYSTAL_GLASS,
            )?;
        }
        connection.send(COMPOSITOR, 0, Arguments::new().new_id(SURFACE))?;
        connection.send(
            WM_BASE,
            2,
            Arguments::new().new_id(XDG_SURFACE).object(SURFACE),
        )?;
        connection.send(XDG_SURFACE, 1, Arguments::new().new_id(TOPLEVEL))?;
        connection.send(TOPLEVEL, 2, Arguments::new().string(title))?;
        connection.send(TOPLEVEL, 3, Arguments::new().string(app_id))?;
        connection.send(SURFACE, 6, Arguments::new())?;
        Ok(Self {
            connection,
            next_id: FIRST_DYNAMIC_ID,
            buffers: HashSet::new(),
            callbacks: HashSet::new(),
            pending_size: initial_size,
            size: initial_size,
            data_device,
            data_sources: HashMap::new(),
            data_offers: HashMap::new(),
            selection_offer: None,
            pending_paste: None,
            last_serial: 0,
            popups: HashMap::new(),
            pointer_popup: None,
            crystal_theme,
            crystal_glass,
            tokens: Tokens::default(),
        })
    }

    pub fn tokens(&self) -> Tokens {
        self.tokens
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn set_nonblocking(&self, enabled: bool) -> io::Result<()> {
        self.connection.set_nonblocking(enabled)
    }

    /// Returns the next event without sleeping, or `None` when nothing is
    /// pending; pair it with [`Self::wait`].
    pub fn poll_event(&mut self) -> io::Result<Option<Event>> {
        while let Some(message) = self.connection.try_receive()? {
            if let Some(event) = self.handle(message)? {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }

    /// Blocks until the next event.
    pub fn next_event(&mut self) -> io::Result<Event> {
        loop {
            let message = self.connection.receive()?;
            if let Some(event) = self.handle(message)? {
                return Ok(event);
            }
        }
    }

    /// Sleeps until the compositor sends something, a pending clipboard
    /// paste has data, one of `extra` is readable, or `timeout` expires.
    /// Returns immediately when a message is already buffered.
    pub fn wait(
        &self,
        extra: &[crystal_sys::fd::BorrowedFd<'_>],
        timeout: Option<std::time::Duration>,
    ) -> io::Result<()> {
        use crystal_sys::poll::PollFd;
        if self.connection.has_buffered_message() {
            return Ok(());
        }
        let mut fds = vec![PollFd::readable(self.connection.as_fd())];
        if let Some(paste) = &self.pending_paste {
            fds.push(PollFd::readable(paste.reader.as_fd()));
        }
        fds.extend(extra.iter().map(|fd| PollFd::readable(*fd)));
        crystal_sys::poll::wait(&mut fds, timeout).map(|_| ())
    }

    /// Translates one message; `None` means it produced no event.
    fn handle(&mut self, mut message: crystal_wayland::Message) -> io::Result<Option<Event>> {
        if let Some(state) = self.popups.get_mut(&message.sender_id) {
            match message.opcode {
                0 => {
                    let mut reader = Reader::new(&message.body);
                    let _x = reader.int()?;
                    let _y = reader.int()?;
                    state.width = reader.int()?.max(1) as u32;
                    state.height = reader.int()?.max(1) as u32;
                    return Ok(None);
                }
                1 => {
                    return Ok(Some(Event::PopupDone {
                        popup: Popup(message.sender_id),
                    }));
                }
                _ => {}
            }
        }
        let popup_surface = self.popups.iter().find_map(|(popup, state)| {
            (state.xdg_surface == message.sender_id).then_some((
                *popup,
                state.xdg_surface,
                state.width,
                state.height,
            ))
        });
        if let Some((popup, xdg_surface, width, height)) = popup_surface
            && message.opcode == 0
        {
            let serial = Reader::new(&message.body).uint()?;
            self.connection
                .send(xdg_surface, 4, Arguments::new().uint(serial))?;
            return Ok(Some(Event::PopupConfigure {
                popup: Popup(popup),
                width,
                height,
            }));
        }
        match (message.sender_id, message.opcode) {
            (WM_BASE, 0) => {
                let serial = Reader::new(&message.body).uint()?;
                self.connection
                    .send(WM_BASE, 3, Arguments::new().uint(serial))?;
            }
            (TOPLEVEL, 0) => {
                let mut reader = Reader::new(&message.body);
                let width = reader.int()?;
                let height = reader.int()?;
                if width > 0 && height > 0 {
                    self.pending_size = (width as u32, height as u32);
                }
            }
            (TOPLEVEL, 1) => return Ok(Some(Event::Close)),
            (XDG_SURFACE, 0) => {
                let serial = Reader::new(&message.body).uint()?;
                self.connection
                    .send(XDG_SURFACE, 4, Arguments::new().uint(serial))?;
                self.size = self.pending_size;
                return Ok(Some(Event::Configure {
                    width: self.size.0,
                    height: self.size.1,
                }));
            }
            (POINTER, 0) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let surface = reader.uint()?;
                self.pointer_popup = self
                    .popups
                    .iter()
                    .find_map(|(popup, state)| (state.surface == surface).then_some(Popup(*popup)));
                return Ok(Some(Event::PointerEnter {
                    x: from_fixed(reader.int()?),
                    y: from_fixed(reader.int()?),
                    popup: self.pointer_popup,
                }));
            }
            (POINTER, 1) => {
                self.pointer_popup = None;
                return Ok(Some(Event::PointerLeave));
            }
            (POINTER, 2) => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                return Ok(Some(Event::PointerMotion {
                    x: from_fixed(reader.int()?),
                    y: from_fixed(reader.int()?),
                    popup: self.pointer_popup,
                }));
            }
            (POINTER, 3) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let _time = reader.uint()?;
                let button = reader.uint()?;
                let state = reader.uint()?;
                return Ok(Some(Event::PointerButton {
                    button,
                    pressed: state == 1,
                    popup: self.pointer_popup,
                }));
            }
            (POINTER, 4) => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                return Ok(Some(Event::PointerAxis {
                    axis: reader.uint()?,
                    value: from_fixed(reader.int()?),
                }));
            }
            (KEYBOARD, 3) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let _time = reader.uint()?;
                let key = reader.uint()?;
                let state = reader.uint()?;
                return Ok(Some(Event::Key {
                    key,
                    pressed: state == 1,
                }));
            }
            (KEYBOARD, 4) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let depressed = reader.uint()?;
                let _latched = reader.uint()?;
                let locked = reader.uint()?;
                let _group = reader.uint()?;
                return Ok(Some(Event::Modifiers { depressed, locked }));
            }
            (DATA_DEVICE, 0) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                self.data_offers.insert(offer, Vec::new());
            }
            (DATA_DEVICE, 5) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                self.selection_offer = (offer != 0).then_some(offer);
            }
            (sender, 0) if self.data_offers.contains_key(&sender) => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                self.data_offers.entry(sender).or_default().push(mime_type);
            }
            (sender, 1) if self.data_sources.contains_key(&sender) => {
                let _mime_type = Reader::new(&message.body).string()?;
                let fd = message.fds.pop().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "clipboard send missing fd")
                })?;
                if let Some(bytes) = self.data_sources.get(&sender) {
                    let bytes = bytes.clone();
                    std::thread::spawn(move || {
                        let mut destination = File::from(fd);
                        let _ = destination.write_all(&bytes);
                    });
                }
            }
            (sender, 2) if self.data_sources.remove(&sender).is_some() => {
                self.connection.send(sender, 1, Arguments::new())?;
            }
            (sender, 0) if self.buffers.remove(&sender) => {
                self.connection.send(sender, 0, Arguments::new())?;
            }
            (sender, 0) if self.callbacks.remove(&sender) => {
                return Ok(Some(Event::Frame));
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_TOKENS) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let wire = crystal_renderer::ThemeWire {
                    side: reader.uint()?,
                    k: reader.uint()?,
                    luma: reader.uint()?,
                    accent: reader.uint()?,
                    flags: reader.uint()?,
                };
                if let Some(tokens) = wire.to_tokens()
                    && !self.tokens.visual_eq(&tokens)
                {
                    self.tokens = tokens;
                    return Ok(Some(Event::Theme(tokens)));
                }
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_SURFACE_TOKENS) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let wire = crystal_renderer::ThemeWire {
                    side: reader.uint()?,
                    k: reader.uint()?,
                    luma: reader.uint()?,
                    accent: reader.uint()?,
                    flags: reader.uint()?,
                };
                if surface == SURFACE
                    && let Some(tokens) = wire.to_tokens()
                    && !self.tokens.visual_eq(&tokens)
                {
                    self.tokens = tokens;
                    return Ok(Some(Event::Theme(tokens)));
                }
            }
            _ => return Ok(Some(Event::Other)),
        }
        Ok(None)
    }

    pub fn set_glass_regions(&mut self, regions: &[GlassRegion]) -> io::Result<()> {
        self.send_glass_regions(SURFACE, regions)
    }

    pub fn set_popup_glass_regions(
        &mut self,
        popup: Popup,
        regions: &[GlassRegion],
    ) -> io::Result<()> {
        let surface = self
            .popups
            .get(&popup.0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "popup is not active"))?
            .surface;
        self.send_glass_regions(surface, regions)
    }

    fn send_glass_regions(&mut self, surface: u32, regions: &[GlassRegion]) -> io::Result<()> {
        if !self.crystal_glass {
            return Ok(());
        }
        let clipped = if regions.len() > crystal_renderer::MAX_GLASS_REGIONS {
            &regions[..crystal_renderer::MAX_GLASS_REGIONS]
        } else {
            regions
        };
        let encoded = GlassRegion::encode_slice(clipped);
        self.connection.send(
            CRYSTAL_GLASS,
            protocol::GLASS_REQ_SET_REGIONS,
            Arguments::new().object(surface).array(&encoded),
        )
    }

    pub fn draw(&mut self, width: u32, height: u32, pixels: &[u32]) -> io::Result<()> {
        self.draw_surface(SURFACE, width, height, pixels, false)
    }

    pub fn draw_argb(&mut self, width: u32, height: u32, pixels: &[u32]) -> io::Result<()> {
        self.draw_surface(SURFACE, width, height, pixels, true)
    }

    fn draw_surface(
        &mut self,
        surface: u32,
        width: u32,
        height: u32,
        pixels: &[u32],
        argb: bool,
    ) -> io::Result<()> {
        let expected = width as usize * height as usize;
        if width == 0 || height == 0 || pixels.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid window buffer",
            ));
        }
        let pool = self.allocate_id();
        let buffer = self.allocate_id();
        let callback = self.allocate_id();
        let file = crystal_sys::shm::pixel_memfd("crystal-client-buffer", pixels)?;
        self.connection.send_fd(
            SHM,
            0,
            Arguments::new().new_id(pool).int((expected * 4) as i32),
            file.as_fd(),
        )?;
        self.connection.send(
            pool,
            0,
            Arguments::new()
                .new_id(buffer)
                .int(0)
                .int(width as i32)
                .int(height as i32)
                .int((width * 4) as i32)
                .uint(u32::from(!argb)),
        )?;
        self.connection
            .send(surface, 1, Arguments::new().object(buffer).int(0).int(0))?;
        self.connection.send(
            surface,
            2,
            Arguments::new()
                .int(0)
                .int(0)
                .int(width as i32)
                .int(height as i32),
        )?;
        self.connection
            .send(surface, 3, Arguments::new().new_id(callback))?;
        self.connection.send(surface, 6, Arguments::new())?;
        self.connection.send(pool, 1, Arguments::new())?;
        self.buffers.insert(buffer);
        self.callbacks.insert(callback);
        Ok(())
    }

    pub fn create_popup(
        &mut self,
        anchor_x: i32,
        anchor_y: i32,
        width: u32,
        height: u32,
    ) -> io::Result<Popup> {
        let positioner = self.allocate_id();
        let surface = self.allocate_id();
        let xdg_surface = self.allocate_id();
        let popup = self.allocate_id();
        self.connection
            .send(WM_BASE, 1, Arguments::new().new_id(positioner))?;
        self.connection.send(
            positioner,
            1,
            Arguments::new().int(width as i32).int(height as i32),
        )?;
        self.connection.send(
            positioner,
            2,
            Arguments::new().int(anchor_x).int(anchor_y).int(1).int(1),
        )?;
        self.connection
            .send(positioner, 3, Arguments::new().uint(8))?;
        self.connection
            .send(positioner, 4, Arguments::new().uint(8))?;
        self.connection
            .send(COMPOSITOR, 0, Arguments::new().new_id(surface))?;
        self.connection.send(
            WM_BASE,
            2,
            Arguments::new().new_id(xdg_surface).object(surface),
        )?;
        self.connection.send(
            xdg_surface,
            2,
            Arguments::new()
                .new_id(popup)
                .object(XDG_SURFACE)
                .object(positioner),
        )?;
        self.connection.send(positioner, 0, Arguments::new())?;
        self.connection.send(surface, 6, Arguments::new())?;
        self.popups.insert(
            popup,
            PopupState {
                surface,
                xdg_surface,
                width,
                height,
            },
        );
        Ok(Popup(popup))
    }

    pub fn draw_popup(
        &mut self,
        popup: Popup,
        width: u32,
        height: u32,
        pixels: &[u32],
    ) -> io::Result<()> {
        let surface = self
            .popups
            .get(&popup.0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "popup is not active"))?
            .surface;
        self.draw_surface(surface, width, height, pixels, false)
    }

    pub fn draw_popup_argb(
        &mut self,
        popup: Popup,
        width: u32,
        height: u32,
        pixels: &[u32],
    ) -> io::Result<()> {
        let surface = self
            .popups
            .get(&popup.0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "popup is not active"))?
            .surface;
        self.draw_surface(surface, width, height, pixels, true)
    }

    pub fn destroy_popup(&mut self, popup: Popup) -> io::Result<()> {
        if let Some(state) = self.popups.remove(&popup.0) {
            self.connection.send(popup.0, 0, Arguments::new())?;
            self.connection
                .send(state.xdg_surface, 0, Arguments::new())?;
            self.connection.send(state.surface, 0, Arguments::new())?;
        }
        Ok(())
    }

    pub fn set_clipboard_text(&mut self, text: &str) -> io::Result<bool> {
        if !self.data_device {
            return Ok(false);
        }
        let source = self.allocate_id();
        self.connection
            .send(DATA_DEVICE_MANAGER, 0, Arguments::new().new_id(source))?;
        self.connection.register_fd_event(source, 1, 1);
        self.connection.send(
            source,
            0,
            Arguments::new().string("text/plain;charset=utf-8"),
        )?;
        self.connection
            .send(source, 0, Arguments::new().string("text/plain"))?;
        self.connection.send(
            DATA_DEVICE,
            1,
            Arguments::new().object(source).uint(self.last_serial),
        )?;
        self.data_sources.insert(source, text.as_bytes().to_vec());
        Ok(true)
    }

    pub fn request_clipboard_text(&mut self) -> io::Result<bool> {
        let Some(offer) = self.selection_offer else {
            return Ok(false);
        };
        let Some(mime_types) = self.data_offers.get(&offer) else {
            return Ok(false);
        };
        let mime_type = if mime_types
            .iter()
            .any(|mime| mime == "text/plain;charset=utf-8")
        {
            "text/plain;charset=utf-8"
        } else if mime_types.iter().any(|mime| mime == "text/plain") {
            "text/plain"
        } else {
            return Ok(false);
        };
        let (reader, writer) = pipe()?;
        self.connection
            .send_fd(offer, 1, Arguments::new().string(mime_type), writer.as_fd())?;
        drop(writer);
        self.pending_paste = Some(PendingPaste {
            reader,
            bytes: Vec::new(),
        });
        Ok(true)
    }

    pub fn take_clipboard_text(&mut self) -> io::Result<Option<String>> {
        let Some(pending) = self.pending_paste.as_mut() else {
            return Ok(None);
        };
        let mut buffer = [0u8; 4096];
        loop {
            match std::io::Read::read(&mut pending.reader, &mut buffer) {
                Ok(0) => {
                    let pending = self.pending_paste.take().unwrap();
                    return String::from_utf8(pending.bytes).map(Some).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "clipboard is not UTF-8")
                    });
                }
                Ok(count) => {
                    if pending.bytes.len() + count > 4 * 1024 * 1024 {
                        self.pending_paste = None;
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "clipboard exceeds 4 MiB",
                        ));
                    }
                    pending.bytes.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => {
                    self.pending_paste = None;
                    return Err(error);
                }
            }
        }
    }

    fn allocate_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(FIRST_DYNAMIC_ID);
        id
    }
}

fn bind(
    connection: &mut Connection,
    globals: &HashMap<String, (u32, u32)>,
    interface: &str,
    version: u32,
    id: u32,
) -> io::Result<()> {
    let (name, offered) = globals
        .get(interface)
        .copied()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("missing {interface}")))?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(name)
            .string(interface)
            .uint(version.min(offered))
            .new_id(id),
    )
}

fn display_path() -> io::Result<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "WAYLAND_DISPLAY is unset"))?;
    let display = PathBuf::from(display);
    if display.is_absolute() {
        return Ok(display);
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    Ok(PathBuf::from(runtime).join(display))
}

fn from_fixed(value: i32) -> f64 {
    f64::from(value) / 256.0
}

fn pipe() -> io::Result<(File, File)> {
    crystal_sys::pipe::nonblocking_read_pipe()
}

pub struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl Canvas {
    pub fn new(width: u32, height: u32, color: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![color; width as usize * height as usize],
        }
    }

    fn clip_bounds(&self, x: i32, y: i32, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let left = x.max(0) as u32;
        let top = y.max(0) as u32;
        let right = (i64::from(x) + i64::from(width)).clamp(0, i64::from(self.width)) as u32;
        let bottom = (i64::from(y) + i64::from(height)).clamp(0, i64::from(self.height)) as u32;
        (left, top, right, bottom)
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: u32) {
        let (left, top, right, bottom) = self.clip_bounds(x, y, width, height);
        for row in top..bottom {
            let start = (row * self.width + left) as usize;
            let end = (row * self.width + right) as usize;
            self.pixels[start..end].fill(color);
        }
    }

    pub fn blend_rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: u32) {
        let (left, top, right, bottom) = self.clip_bounds(x, y, width, height);
        for row in top..bottom {
            let start = (row * self.width + left) as usize;
            let end = (row * self.width + right) as usize;
            for pixel in &mut self.pixels[start..end] {
                *pixel = crystal_renderer::over(*pixel, color);
            }
        }
    }

    pub fn renderer_canvas(&mut self) -> crystal_renderer::Canvas<'_> {
        crystal_renderer::Canvas::new(&mut self.pixels, self.width, self.height)
    }

    pub fn text(&mut self, mut x: i32, y: i32, text: &str, color: u32, scale: u32) {
        let scale = scale.max(1);
        if let Some(font) = outline_font()
            && let Ok(mut font) = font.lock()
        {
            font.draw(
                &mut self.pixels,
                self.width,
                self.height,
                x,
                y,
                text,
                color,
                (11 * scale).min(u32::from(u16::MAX)) as u16,
            );
            return;
        }
        for character in text.chars() {
            let glyph = glyph(character.to_ascii_uppercase());
            for (row, bits) in glyph.into_iter().enumerate() {
                for column in 0..5 {
                    if bits & (1 << (4 - column)) != 0 {
                        self.fill_rect(
                            x + column * scale as i32,
                            y + row as i32 * scale as i32,
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
            x += 6 * scale as i32;
        }
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn into_pixels(self) -> Vec<u32> {
        self.pixels
    }
}

fn outline_font() -> Option<&'static std::sync::Mutex<crystal_renderer::SoftwareFont>> {
    static FONT: std::sync::OnceLock<Option<std::sync::Mutex<crystal_renderer::SoftwareFont>>> =
        std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        crystal_renderer::SoftwareFont::open_default()
            .ok()
            .map(std::sync::Mutex::new)
    })
    .as_ref()
}

fn glyph(character: char) -> [u8; 7] {
    match character {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 14],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [31, 4, 4, 4, 4, 4, 31],
        'J' => [7, 2, 2, 2, 18, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 16, 30, 1, 1, 30],
        '6' => [14, 16, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 1, 14],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        ':' => [0, 4, 4, 0, 4, 4, 0],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        '/' => [1, 2, 2, 4, 8, 8, 16],
        '#' => [10, 31, 10, 10, 31, 10, 0],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    #[test]
    fn canvas_clips_shapes_and_renders_text_deterministically() {
        let mut canvas = Canvas::new(24, 12, 0xff000000);
        canvas.fill_rect(-2, 2, 6, 4, 0xffffffff);
        canvas.text(6, 2, "A1", 0xff00d4ff, 1);
        assert_eq!(
            canvas
                .pixels()
                .iter()
                .filter(|pixel| **pixel == 0xffffffff)
                .count(),
            16
        );
        assert!(
            canvas
                .pixels()
                .iter()
                .any(|pixel| { *pixel != 0xff000000 && *pixel != 0xffffffff })
        );
        let expected = canvas.pixels().to_vec();
        let mut repeated = Canvas::new(24, 12, 0xff000000);
        repeated.fill_rect(-2, 2, 6, 4, 0xffffffff);
        repeated.text(6, 2, "A1", 0xff00d4ff, 1);
        assert_eq!(repeated.pixels(), expected);
    }

    #[test]
    fn clipboard_pipe_handles_payloads_larger_than_pipe_capacity() {
        let (mut reader, mut writer) = pipe().unwrap();
        let expected = vec![0x5a; 256 * 1024];
        let outgoing = expected.clone();
        let thread = std::thread::spawn(move || writer.write_all(&outgoing).unwrap());
        let started = std::time::Instant::now();
        let mut received = Vec::new();
        let mut buffer = [0u8; 8192];
        while started.elapsed() < std::time::Duration::from_secs(2) {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => received.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(error) => panic!("pipe read failed: {error}"),
            }
        }
        thread.join().unwrap();
        assert_eq!(received, expected);
    }

    #[test]
    fn protocol_xml_matches_client_opcode_tables() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        for (file, expected_name, expected_version, expected_reqs, expected_evts) in [
            (
                "crystal_theme_v1.xml",
                "crystal_theme_v1",
                protocol::CRYSTAL_THEME_VERSION,
                protocol::THEME_REQUESTS,
                protocol::THEME_EVENTS,
            ),
            (
                "crystal_glass_v1.xml",
                "crystal_glass_v1",
                protocol::CRYSTAL_GLASS_VERSION,
                protocol::GLASS_REQUESTS,
                protocol::GLASS_EVENTS,
            ),
        ] {
            let xml = std::fs::read_to_string(root.join(file)).unwrap();
            let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
            assert_eq!(interfaces.len(), 1, "{file}");
            let iface = &interfaces[0];
            assert_eq!(iface.name, expected_name);
            assert_eq!(iface.version, expected_version);
            let reqs = iface
                .requests
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.as_str()))
                .collect::<Vec<_>>();
            let evts = iface
                .events
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(reqs, expected_reqs, "{file} requests");
            assert_eq!(evts, expected_evts, "{file} events");
        }
    }
}
