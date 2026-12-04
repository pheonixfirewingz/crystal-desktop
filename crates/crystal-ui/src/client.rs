//! Small retained client foundation shared by Crystal's core applications.
use crate::geom::DamageList;
pub use crystal_renderer::{GlassKind, GlassRegion, Rect, Side, Theme, Tokens, rgba};
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod protocol {
    pub const CRYSTAL_THEME_VERSION: u32 = 2;
    pub const THEME_REQ_DESTROY: u16 = 0;
    pub const THEME_EVT_TOKENS: u16 = 0;
    pub const THEME_EVT_SURFACE_TOKENS: u16 = 1;
    pub const THEME_EVT_LAYOUT: u16 = 2;
    pub const LAYOUT_DESKTOP: u32 = 0;
    pub const LAYOUT_COMPACT: u32 = 1;
    pub const THEME_REQUESTS: &[(u16, &str)] = &[(THEME_REQ_DESTROY, "destroy")];
    pub const THEME_EVENTS: &[(u16, &str)] = &[
        (THEME_EVT_TOKENS, "tokens"),
        (THEME_EVT_SURFACE_TOKENS, "surface_tokens"),
        (THEME_EVT_LAYOUT, "layout"),
    ];

    pub const CRYSTAL_GLASS_VERSION: u32 = 1;
    pub const GLASS_REQ_SET_REGIONS: u16 = 0;
    pub const GLASS_REQ_DESTROY: u16 = 1;
    pub const GLASS_REQUESTS: &[(u16, &str)] = &[
        (GLASS_REQ_SET_REGIONS, "set_regions"),
        (GLASS_REQ_DESTROY, "destroy"),
    ];
    pub const GLASS_EVENTS: &[(u16, &str)] = &[];

    /// `crystal_a11y_provider_v1` (`protocols/crystal_a11y_v1.xml`).
    pub const A11Y_PROVIDER_VERSION: u32 = 1;
    pub const A11Y_REQ_DESTROY: u16 = 0;
    pub const A11Y_REQ_SNAPSHOT: u16 = 1;
    pub const A11Y_REQ_CHANGED: u16 = 2;
    pub const A11Y_REQ_PERFORMED: u16 = 3;
    pub const A11Y_REQ_SET_PRIVATE: u16 = 4;
    pub const A11Y_EVT_SUBSCRIBE: u16 = 0;
    pub const A11Y_EVT_SNAPSHOT_REQUEST: u16 = 1;
    pub const A11Y_EVT_PERFORM: u16 = 2;
    pub const A11Y_PERFORMED_OK: u32 = 0;
    pub const A11Y_PERFORMED_REFUSED: u32 = 1;
    pub const A11Y_PERFORMED_UNKNOWN: u32 = 2;
    pub const A11Y_REQUESTS: &[(u16, &str)] = &[
        (A11Y_REQ_DESTROY, "destroy"),
        (A11Y_REQ_SNAPSHOT, "snapshot"),
        (A11Y_REQ_CHANGED, "changed"),
        (A11Y_REQ_PERFORMED, "performed"),
        (A11Y_REQ_SET_PRIVATE, "set_private"),
    ];
    pub const A11Y_EVENTS: &[(u16, &str)] = &[
        (A11Y_EVT_SUBSCRIBE, "subscribe"),
        (A11Y_EVT_SNAPSHOT_REQUEST, "snapshot_request"),
        (A11Y_EVT_PERFORM, "perform"),
    ];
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
const CRYSTAL_SHELL: u32 = 17;
const LINUX_DMABUF: u32 = 18;
const DMABUF_FEEDBACK: u32 = 19;
const DMABUF_SYNC: u32 = 20;
const DECORATION_MANAGER: u32 = 21;
const CRYSTAL_A11Y: u32 = 22;
const VIEWPORTER: u32 = 23;
const FRACTIONAL_SCALE_MANAGER: u32 = 24;
const OUTPUT: u32 = 25;
const TEXT_INPUT_MANAGER: u32 = 26;
const TEXT_INPUT: u32 = 27;
const FIRST_DYNAMIC_ID: u32 = 32;

/// `crystal_shell_v1` (trusted shell only) version and the requests the
/// runtime issues itself.
pub const CRYSTAL_SHELL_VERSION: u32 = 1;
const SHELL_REQ_SET_ROLE: u16 = 6;
const SHELL_REQ_SET_POSITION: u16 = 11;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Configure {
        width: u32,
        height: u32,
    },
    Theme(Tokens),
    Layout(bool),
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
        latched: u32,
        locked: u32,
        group: u32,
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
    data_offers: HashMap<u32, DataOfferInfo>,
    selection_offer: Option<u32>,
    pending_paste: Option<PendingPaste>,
    last_serial: u32,
    popups: HashMap<u32, PopupState>,
    pointer_popup: Option<Popup>,
    crystal_theme: bool,
    crystal_glass: bool,
    tokens: Tokens,
    compact: Option<bool>,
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
            compact: None,
        })
    }

    pub fn tokens(&self) -> Tokens {
        self.tokens
    }

    pub fn compact(&self) -> Option<bool> {
        self.compact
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
                let latched = reader.uint()?;
                let locked = reader.uint()?;
                let group = reader.uint()?;
                return Ok(Some(Event::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                }));
            }
            (DATA_DEVICE, 0) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                self.data_offers.insert(
                    offer,
                    DataOfferInfo {
                        mime_types: Vec::new(),
                        source_actions: 0,
                        chosen_action: 0,
                    },
                );
            }
            (DATA_DEVICE, 5) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                let next = (offer != 0).then_some(offer);
                if let Some(previous) = self.selection_offer.take()
                    && Some(previous) != next
                {
                    self.data_offers.remove(&previous);
                    let _ = self.connection.send(previous, 2, Arguments::new());
                }
                self.selection_offer = next;
            }
            (sender, 0) if self.data_offers.contains_key(&sender) => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.mime_types.push(mime_type);
                }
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
            (CRYSTAL_THEME, protocol::THEME_EVT_LAYOUT) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let compact = match reader.uint()? {
                    protocol::LAYOUT_DESKTOP => false,
                    protocol::LAYOUT_COMPACT => true,
                    _ => return Ok(None),
                };
                if self.compact != Some(compact) {
                    self.compact = Some(compact);
                    return Ok(Some(Event::Layout(compact)));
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
        self.set_clipboard_data(
            &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
            text.as_bytes().to_vec(),
        )
    }

    /// Offers `bytes` as the clipboard selection under each of `mime_types`
    /// (an image as `image/png`, for example).
    pub fn set_clipboard_data(&mut self, mime_types: &[&str], bytes: Vec<u8>) -> io::Result<bool> {
        if !self.data_device {
            return Ok(false);
        }
        let source = self.allocate_id();
        self.connection
            .send(DATA_DEVICE_MANAGER, 0, Arguments::new().new_id(source))?;
        self.connection.register_fd_event(source, 1, 1);
        for mime in mime_types {
            self.connection
                .send(source, 0, Arguments::new().string(mime))?;
        }
        self.connection.send(
            DATA_DEVICE,
            1,
            Arguments::new().object(source).uint(self.last_serial),
        )?;
        self.data_sources.insert(source, bytes);
        Ok(true)
    }

    pub fn request_clipboard_text(&mut self) -> io::Result<bool> {
        let Some(offer) = self.selection_offer else {
            return Ok(false);
        };
        let Some(info) = self.data_offers.get(&offer) else {
            return Ok(false);
        };
        let mime_types = &info.mime_types;
        let mime_type = [
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "text/plain",
            "TEXT",
        ]
        .into_iter()
        .find(|candidate| mime_types.iter().any(|mime| mime == candidate));
        let Some(mime_type) = mime_type else {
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

/// Stable identifier for a surface managed by [`WaylandRuntime`] and [`crate::App`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(pub u32);

impl SurfaceId {
    pub const PRIMARY: Self = Self(0);
}

/// Wayland shell role for a surface created in [`WaylandRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceRoleSpec {
    Toplevel {
        title: String,
        app_id: String,
    },
    Popup {
        parent: SurfaceId,
        anchor_x: i32,
        anchor_y: i32,
        anchor_w: i32,
        anchor_h: u32,
        width: u32,
        height: u32,
    },
    /// Bare `wl_surface` without `xdg_surface`.
    Raw,
    /// Trusted-shell surface: a bare `wl_surface` given a `crystal_shell_v1`
    /// role and an output position.
    Shell {
        role: u32,
        position: (i32, i32),
    },
}

/// One argument of a raw protocol request sent with
/// [`WaylandRuntime::shell_request`]. `Surface` names a runtime surface and
/// is sent as its `wl_surface` object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireArg {
    Uint(u32),
    Int(i32),
    Surface(SurfaceId),
    Str(String),
}

/// Specification used to create a surface in [`WaylandRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceSpec {
    pub role: SurfaceRoleSpec,
    pub initial_size: (u32, u32),
    pub min_size: Option<(u32, u32)>,
    pub argb: bool,
}

impl SurfaceSpec {
    pub fn toplevel(title: impl Into<String>, app_id: impl Into<String>, size: (u32, u32)) -> Self {
        Self {
            role: SurfaceRoleSpec::Toplevel {
                title: title.into(),
                app_id: app_id.into(),
            },
            initial_size: size,
            min_size: None,
            argb: true,
        }
    }

    /// Sets the logical minimum content size advertised via `xdg_toplevel.set_min_size`.
    pub const fn with_min_size(mut self, width: u32, height: u32) -> Self {
        self.min_size = Some((width, height));
        self
    }
}

/// Events emitted by [`WaylandRuntime::poll_event`], tagged with target [`SurfaceId`].
#[derive(Clone, Debug, PartialEq)]
pub enum RuntimeEvent {
    /// The compositor no longer reads a GPU buffer the app shared.
    BufferReleased {
        buffer: u32,
    },
    Configure {
        surface: SurfaceId,
        width: u32,
        height: u32,
    },
    /// Preferred fractional scale (`wp_fractional_scale_v1`) or output scale changed.
    Scale {
        surface: SurfaceId,
        scale: crate::geom::Scale,
    },
    Theme {
        surface: Option<SurfaceId>,
        tokens: Tokens,
    },
    Layout {
        compact: bool,
    },
    Close {
        surface: SurfaceId,
    },
    PointerEnter {
        surface: SurfaceId,
        x: f64,
        y: f64,
    },
    PointerLeave {
        surface: SurfaceId,
    },
    PointerMotion {
        surface: SurfaceId,
        x: f64,
        y: f64,
    },
    PointerButton {
        surface: SurfaceId,
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        surface: SurfaceId,
        axis: u32,
        value: f64,
    },
    KeyboardEnter {
        surface: SurfaceId,
    },
    KeyboardLeave {
        surface: SurfaceId,
    },
    Key {
        surface: SurfaceId,
        key: u32,
        pressed: bool,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    /// `wl_keyboard.repeat_info`: repeats per second (zero: none) and the
    /// delay before the first, in milliseconds.
    RepeatInfo {
        rate: i32,
        delay: i32,
    },
    Keymap(String),
    Frame {
        surface: SurfaceId,
    },
    PopupDone {
        surface: SurfaceId,
    },
    /// A Wayland drag-and-drop operation entered `surface`.
    DragEnter {
        surface: SurfaceId,
        x: f64,
        y: f64,
        mime_types: Vec<String>,
        source_actions: u32,
    },
    /// Pointer moved over `surface` during a Wayland drag-and-drop operation.
    DragMotion {
        surface: SurfaceId,
        x: f64,
        y: f64,
    },
    /// Wayland drag-and-drop left `surface`.
    DragLeave {
        surface: SurfaceId,
    },
    /// A Wayland drag started by this client finished or was cancelled.
    DragFinished {
        cancelled: bool,
        action: u32,
    },
    /// A `crystal_shell_v1` event (trusted shell only), undecoded.
    Protocol {
        opcode: u16,
        body: Vec<u8>,
    },
    /// The compositor starts (`on`) or stops wanting `changed` for a surface.
    A11ySubscribe {
        surface: SurfaceId,
        on: bool,
    },
    /// Describe `surface` now; answer with [`WaylandRuntime::a11y_snapshot`].
    A11ySnapshotRequest {
        serial: u32,
        surface: SurfaceId,
    },
    /// Run `action` (a raw `action` code) on node `node` of `surface`;
    /// answer with [`WaylandRuntime::a11y_performed`]. `surface` is `None`
    /// when the event named a surface this client does not have.
    A11yPerform {
        serial: u32,
        surface: Option<SurfaceId>,
        node: u64,
        /// The generation of the snapshot the consumer read `node` from.
        generation: u64,
        action: u32,
        value: String,
    },
    /// The input method's changes to the focused text field, applied at
    /// once (`zwp_text_input_v3.done`): delete around the caret (bytes
    /// before, after), insert `commit`, then show `preedit` (text and its
    /// cursor, a byte offset) at the caret. No preedit clears it.
    TextInput {
        delete: (u32, u32),
        commit: Option<String>,
        preedit: Option<(String, Option<usize>)>,
    },
}

/// What a text field tells the input method ([`WaylandRuntime::sync_text_input`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInputState {
    pub surface: SurfaceId,
    /// Text around the caret, with the caret and anchor as byte offsets.
    pub surrounding: Option<(String, u32, u32)>,
    /// `zwp_text_input_v3` content hint and purpose.
    pub hint: u32,
    pub purpose: u32,
    /// The caret in surface coordinates `(x, y, width, height)`.
    pub cursor: Option<(i32, i32, i32, i32)>,
}

/// Pending `zwp_text_input_v3` events until `done`.
#[derive(Debug, Default)]
struct TextInputPending {
    preedit: Option<(String, Option<usize>)>,
    commit: Option<String>,
    delete: (u32, u32),
}

/// Completed drag-and-drop payload read asynchronously from a `wl_data_offer`.
#[derive(Clone, Debug)]
pub struct DropPayload {
    pub surface: SurfaceId,
    pub x: f64,
    pub y: f64,
    pub action: u32,
    pub mime: String,
    pub bytes: Vec<u8>,
}

struct DataOfferInfo {
    mime_types: Vec<String>,
    source_actions: u32,
    chosen_action: u32,
}

struct ActiveDragSource {
    id: u32,
    payloads: Vec<(String, Vec<u8>)>,
    icon_surface: Option<u32>,
    chosen_action: u32,
}

struct ActiveDragOffer {
    id: u32,
    serial: u32,
    surface: SurfaceId,
    x: f64,
    y: f64,
    accepted_mime: Option<String>,
    chosen_action: u32,
}

struct PendingDrop {
    offer: u32,
    surface: SurfaceId,
    x: f64,
    y: f64,
    action: u32,
    mime: String,
    reader: File,
    bytes: Vec<u8>,
}

/// Readiness outcome returned by [`WaylandRuntime::wait`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitResult {
    pub wayland_ready: bool,
    pub timed_out: bool,
    extra_ready_mask: u32,
}

impl WaitResult {
    #[inline]
    pub fn is_extra_ready(self, index: usize) -> bool {
        index < 32 && (self.extra_ready_mask & (1u32 << index)) != 0
    }
}

struct ShmSlot {
    pool_id: u32,
    buffer_id: u32,
    _file: File,
    mapping: crystal_sys::shm::Mapping,
    width: u32,
    height: u32,
    argb: bool,
    busy: bool,
    pending_sync: DamageList,
    /// Never painted: the memfd is all zeros and none of it is resident.
    zeroed: bool,
}

impl ShmSlot {
    fn sync_damage(&mut self, pixels: &[u32], opacity: f32) {
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
        let full = crystal_renderer::Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };
        self.pending_sync.clip_to(full);
        let bytes = self.mapping.bytes_mut();
        let stride_px = self.width as usize;
        for rect in self.pending_sync.as_slice() {
            let x0 = rect.x.max(0) as usize;
            let y0 = rect.y.max(0) as usize;
            let w = rect.width as usize;
            let h = rect.height as usize;
            for row in y0..y0 + h {
                let px_start = row * stride_px + x0;
                let byte_start = px_start * 4;
                let dst = &mut bytes[byte_start..byte_start + w * 4];
                for (target, &pixel) in dst.chunks_exact_mut(4).zip(&pixels[px_start..px_start + w])
                {
                    let pixel = if alpha >= 255 {
                        pixel
                    } else {
                        scale_premultiplied(pixel, alpha)
                    };
                    // A new slot is already zero: skipping transparent
                    // pixels keeps their pages unallocated.
                    if pixel != 0 || !self.zeroed {
                        target.copy_from_slice(&pixel.to_ne_bytes());
                    }
                }
            }
        }
        self.zeroed = false;
        self.pending_sync.clear();
    }
}

/// `pixel` (premultiplied ARGB) with every channel scaled by `alpha`/255.
pub(crate) fn scale_premultiplied(pixel: u32, alpha: u32) -> u32 {
    let scale = |shift: u32| ((((pixel >> shift) & 255) * alpha + 127) / 255) << shift;
    scale(24) | scale(16) | scale(8) | scale(0)
}

struct RuntimeSurface {
    wl_surface: u32,
    xdg_surface: Option<u32>,
    xdg_toplevel: Option<u32>,
    xdg_popup: Option<u32>,
    pending_size: (u32, u32),
    size: (u32, u32),
    logical_size: (u32, u32),
    scale: crate::geom::Scale,
    viewport: Option<u32>,
    fractional_scale: Option<u32>,
    viewport_dest_sent: Option<(i32, i32)>,
    buffer_scale_sent: u32,
    configured: bool,
    /// The toplevel's `zxdg_toplevel_decoration_v1` (Crystal's frame).
    decoration: Option<u32>,
    slots: [Option<ShmSlot>; 2],
}

/// Multi-surface Wayland client runtime driving all surfaces of an application
/// over a single nonblocking Wayland socket with reusable double-buffered SHM
/// slots and damage commits.
pub struct WaylandRuntime {
    connection: Connection,
    next_id: u32,
    surfaces: HashMap<SurfaceId, RuntimeSurface>,
    wl_surface_to_id: HashMap<u32, SurfaceId>,
    xdg_surface_to_id: HashMap<u32, SurfaceId>,
    toplevel_to_id: HashMap<u32, SurfaceId>,
    popup_to_id: HashMap<u32, SurfaceId>,
    fractional_scale_to_id: HashMap<u32, SurfaceId>,
    callbacks: HashMap<u32, SurfaceId>,
    buffer_to_slot: HashMap<u32, (SurfaceId, usize)>,
    ephemeral_buffers: HashSet<u32>,
    pointer_focus: Option<SurfaceId>,
    keyboard_focus: Option<SurfaceId>,
    data_device: bool,
    data_sources: HashMap<u32, Vec<u8>>,
    data_offers: HashMap<u32, DataOfferInfo>,
    selection_offer: Option<u32>,
    pending_paste: Option<PendingPaste>,
    active_drag_source: Option<ActiveDragSource>,
    active_drag_offer: Option<ActiveDragOffer>,
    pending_drop: Option<PendingDrop>,
    last_serial: u32,
    last_pointer_button_serial: u32,
    crystal_theme: bool,
    crystal_glass: bool,
    crystal_shell: bool,
    tokens: Tokens,
    compact: Option<bool>,
    /// The compositor's GPU and the dma-buf layouts it reads, when it
    /// takes GPU buffers (`zwp_linux_dmabuf_v1`).
    gpu: Option<GpuTarget>,
    /// GPU buffers the app made; their releases are reported as events.
    gpu_buffers: HashSet<u32>,
    /// `zxdg_decoration_manager_v1` is bound.
    decorations: bool,
    /// `crystal_a11y_provider_v1` is bound.
    a11y: bool,
    /// `wp_viewporter` is bound.
    viewporter: bool,
    /// `wp_fractional_scale_manager_v1` is bound.
    fractional_scale_manager: bool,
    /// Most recent scale reported by `wp_fractional_scale_v1` or `wl_output`.
    output_scale: crate::geom::Scale,
    /// `zwp_text_input_v3` is bound.
    text_input: bool,
    /// The surface the text input last entered.
    text_input_surface: Option<SurfaceId>,
    /// What was last enabled and committed.
    text_input_sent: Option<TextInputState>,
    text_input_pending: TextInputPending,
}

/// Where an app's GPU rendering goes: the compositor's render node
/// (`dev_t`) and the (fourcc, modifier) pairs it imports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuTarget {
    pub device: u64,
    pub formats: Vec<(u32, u64)>,
}

/// Binds `zwp_linux_dmabuf_v1` and reads its default feedback with one
/// blocking round trip during connection setup. Call it before binding
/// anything else: other events arriving meanwhile would be dropped.
fn discover_gpu(
    connection: &mut Connection,
    globals: &HashMap<String, (u32, u32)>,
) -> io::Result<Option<GpuTarget>> {
    if !globals
        .get("zwp_linux_dmabuf_v1")
        .is_some_and(|&(_, version)| version >= 4)
    {
        return Ok(None);
    }
    bind(connection, globals, "zwp_linux_dmabuf_v1", 4, LINUX_DMABUF)?;
    connection.register_fd_event(DMABUF_FEEDBACK, 1, 1);
    connection.send(LINUX_DMABUF, 2, Arguments::new().new_id(DMABUF_FEEDBACK))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(DMABUF_SYNC))?;
    let mut table = Vec::new();
    let mut device = None;
    let mut indices = Vec::new();
    loop {
        let mut message = connection.receive()?;
        match (message.sender_id, message.opcode) {
            (DMABUF_FEEDBACK, 1) => {
                let size = Reader::new(&message.body).uint()? as usize;
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| io::Error::other("dma-buf format table without fd"))?;
                // Read with positioned I/O, never mapped.
                table = vec![0u8; size.min(1 << 20)];
                crystal_sys::fs::FileExt::read_exact_at(&File::from(fd), &mut table, 0)?;
            }
            (DMABUF_FEEDBACK, 2) => {
                let bytes = Reader::new(&message.body).array()?;
                device = bytes.try_into().ok().map(u64::from_ne_bytes);
            }
            (DMABUF_FEEDBACK, 5) => {
                let bytes = Reader::new(&message.body).array()?;
                indices.extend(
                    bytes
                        .chunks_exact(2)
                        .map(|pair| usize::from(u16::from_ne_bytes([pair[0], pair[1]]))),
                );
            }
            (DMABUF_SYNC, 0) => break,
            _ => {}
        }
    }
    connection.send(DMABUF_FEEDBACK, 0, Arguments::new())?;
    let formats = indices
        .into_iter()
        .filter_map(|index| table.get(index * 16..index * 16 + 16))
        .map(|entry| {
            let format = u32::from_ne_bytes(entry[..4].try_into().expect("four bytes"));
            let modifier = u64::from_ne_bytes(entry[8..].try_into().expect("eight bytes"));
            (format, modifier)
        })
        .collect();
    Ok(device.map(|device| GpuTarget { device, formats }))
}

impl WaylandRuntime {
    pub fn connect_default() -> io::Result<Self> {
        let path = display_path()?;
        Self::connect_to_path(&path)
    }

    pub fn connect_to_path(path: &Path) -> io::Result<Self> {
        Self::connect_connection(Connection::connect(path)?)
    }

    /// Connects over an already-open socket (the trusted shell's inherited
    /// descriptor).
    pub fn connect_stream(stream: crystal_sys::net::UnixStream) -> io::Result<Self> {
        Self::connect_connection(Connection::from_stream(stream)?)
    }

    fn connect_connection(mut connection: Connection) -> io::Result<Self> {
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
        // First, while nothing else is bound: the round trip below reads
        // only its own events, and must not swallow keymaps or theme state.
        let gpu = discover_gpu(&mut connection, &globals)?;
        bind(&mut connection, &globals, "wl_compositor", 4, COMPOSITOR)?;
        bind(&mut connection, &globals, "wl_shm", 1, SHM)?;
        if globals.contains_key("xdg_wm_base") {
            bind(&mut connection, &globals, "xdg_wm_base", 6, WM_BASE)?;
        }
        let decorations = globals.contains_key("zxdg_decoration_manager_v1");
        if decorations {
            bind(
                &mut connection,
                &globals,
                "zxdg_decoration_manager_v1",
                1,
                DECORATION_MANAGER,
            )?;
        }
        let crystal_shell = globals.contains_key("crystal_shell_v1");
        if crystal_shell {
            bind(
                &mut connection,
                &globals,
                "crystal_shell_v1",
                CRYSTAL_SHELL_VERSION,
                CRYSTAL_SHELL,
            )?;
        }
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
        let a11y = globals.contains_key("crystal_a11y_provider_v1");
        if a11y {
            bind(
                &mut connection,
                &globals,
                "crystal_a11y_provider_v1",
                protocol::A11Y_PROVIDER_VERSION,
                CRYSTAL_A11Y,
            )?;
        }
        let viewporter = globals.contains_key("wp_viewporter");
        if viewporter {
            bind(&mut connection, &globals, "wp_viewporter", 1, VIEWPORTER)?;
        }
        let fractional_scale_manager = globals.contains_key("wp_fractional_scale_manager_v1");
        if fractional_scale_manager {
            bind(
                &mut connection,
                &globals,
                "wp_fractional_scale_manager_v1",
                1,
                FRACTIONAL_SCALE_MANAGER,
            )?;
        }
        if globals.contains_key("wl_output") {
            bind(&mut connection, &globals, "wl_output", 4, OUTPUT)?;
        }
        // Composed input and the emoji picker reach text fields through
        // the compositor's input method.
        let text_input =
            globals.contains_key("zwp_text_input_manager_v3") && globals.contains_key("wl_seat");
        if text_input {
            bind(
                &mut connection,
                &globals,
                "zwp_text_input_manager_v3",
                1,
                TEXT_INPUT_MANAGER,
            )?;
            connection.send(
                TEXT_INPUT_MANAGER,
                1,
                Arguments::new().new_id(TEXT_INPUT).object(SEAT),
            )?;
        }
        connection.set_nonblocking(true)?;
        Ok(Self {
            connection,
            next_id: FIRST_DYNAMIC_ID,
            surfaces: HashMap::new(),
            wl_surface_to_id: HashMap::new(),
            xdg_surface_to_id: HashMap::new(),
            toplevel_to_id: HashMap::new(),
            popup_to_id: HashMap::new(),
            fractional_scale_to_id: HashMap::new(),
            callbacks: HashMap::new(),
            buffer_to_slot: HashMap::new(),
            ephemeral_buffers: HashSet::new(),
            pointer_focus: None,
            keyboard_focus: None,
            data_device,
            data_sources: HashMap::new(),
            data_offers: HashMap::new(),
            selection_offer: None,
            pending_paste: None,
            active_drag_source: None,
            active_drag_offer: None,
            pending_drop: None,
            last_serial: 0,
            last_pointer_button_serial: 0,
            crystal_theme,
            crystal_glass,
            crystal_shell,
            tokens: Tokens::default(),
            compact: None,
            gpu,
            gpu_buffers: HashSet::new(),
            decorations,
            a11y,
            viewporter,
            fractional_scale_manager,
            output_scale: crate::geom::Scale::ONE,
            text_input,
            text_input_surface: None,
            text_input_sent: None,
            text_input_pending: TextInputPending::default(),
        })
    }

    /// The surface the text input entered, where composed text goes.
    pub fn text_input_surface(&self) -> Option<SurfaceId> {
        self.text_input_surface
    }

    /// Tells the input method about the focused text field, or that there
    /// is none. Sends only what changed; a field on a surface the text
    /// input has not entered counts as none.
    pub fn sync_text_input(&mut self, wanted: Option<TextInputState>) -> io::Result<()> {
        let wanted =
            wanted.filter(|w| self.text_input && self.text_input_surface == Some(w.surface));
        if wanted == self.text_input_sent {
            return Ok(());
        }
        match &wanted {
            Some(state) => {
                let sent = self.text_input_sent.as_ref();
                if sent.is_none() {
                    // `enable` resets the state: everything follows it.
                    self.connection.send(TEXT_INPUT, 1, Arguments::new())?;
                }
                if let Some((text, cursor, anchor)) = &state.surrounding
                    && sent.is_none_or(|s| s.surrounding != state.surrounding)
                {
                    self.connection.send(
                        TEXT_INPUT,
                        3,
                        Arguments::new()
                            .string(text)
                            .int(*cursor as i32)
                            .int(*anchor as i32),
                    )?;
                }
                if sent.is_none_or(|s| (s.hint, s.purpose) != (state.hint, state.purpose)) {
                    self.connection.send(
                        TEXT_INPUT,
                        5,
                        Arguments::new().uint(state.hint).uint(state.purpose),
                    )?;
                }
                if let Some((x, y, width, height)) = state.cursor
                    && sent.is_none_or(|s| s.cursor != state.cursor)
                {
                    self.connection.send(
                        TEXT_INPUT,
                        6,
                        Arguments::new().int(x).int(y).int(width).int(height),
                    )?;
                }
            }
            None => self.connection.send(TEXT_INPUT, 2, Arguments::new())?,
        }
        self.connection.send(TEXT_INPUT, 7, Arguments::new())?;
        self.text_input_sent = wanted;
        Ok(())
    }

    /// Whether the compositor offered `crystal_a11y_provider_v1`.
    pub fn has_a11y(&self) -> bool {
        self.a11y
    }

    /// Answers `snapshot_request` `serial` with `bytes` (an encoded
    /// snapshot) in a sealed memfd, which is closed once sent.
    pub fn a11y_snapshot(&mut self, serial: u32, bytes: &[u8]) -> io::Result<()> {
        if !self.a11y {
            return Ok(());
        }
        let size = u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "snapshot too large"))?;
        let file = crystal_sys::shm::sealed_memfd("crystal-a11y-snapshot", bytes)?;
        self.connection.send_fd(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_SNAPSHOT,
            Arguments::new().uint(serial).uint(size),
            file.as_fd(),
        )
    }

    /// Tells the compositor a subscribed surface's tree changed.
    pub fn a11y_changed(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        if !self.a11y {
            return Ok(());
        }
        self.connection.send(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_CHANGED,
            Arguments::new().object(wl_surface),
        )
    }

    /// Declares a surface private as a whole (`set_private`): the agent never
    /// sees the window. Sent once, before the surface's first commit.
    pub fn a11y_set_private(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        if !self.a11y {
            return Ok(());
        }
        self.connection.send(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_SET_PRIVATE,
            Arguments::new().object(wl_surface),
        )
    }

    /// Answers `perform` `serial` with a `performed` code.
    pub fn a11y_performed(&mut self, serial: u32, result: u32) -> io::Result<()> {
        if !self.a11y {
            return Ok(());
        }
        self.connection.send(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_PERFORMED,
            Arguments::new().uint(serial).uint(result),
        )
    }

    /// The compositor's GPU, when it takes GPU buffers. Apps that render
    /// with Vulkan open `crystal_sys::gpu::Device::open(Some(device))` on
    /// it, so their buffers need no copy (see [`crate::gpu::GpuSurface`]).
    pub fn gpu_target(&self) -> Option<&GpuTarget> {
        self.gpu.as_ref()
    }

    /// Shares a single-plane dma-buf as a `wl_buffer`. Its releases come
    /// back as [`RuntimeEvent::BufferReleased`].
    pub fn create_gpu_buffer(&mut self, dmabuf: &crystal_sys::gpu::Dmabuf) -> io::Result<u32> {
        if self.gpu.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the compositor takes no GPU buffers",
            ));
        }
        let [plane] = dmabuf.planes.as_slice() else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "multi-plane dma-buf",
            ));
        };
        let params = self.allocate_id();
        let buffer = self.allocate_id();
        self.connection
            .send(LINUX_DMABUF, 1, Arguments::new().new_id(params))?;
        self.connection.send_fd(
            params,
            1,
            Arguments::new()
                .uint(0)
                .uint(plane.offset)
                .uint(plane.stride)
                .uint((dmabuf.modifier >> 32) as u32)
                .uint(dmabuf.modifier as u32),
            plane.fd.as_fd(),
        )?;
        self.connection.send(
            params,
            3,
            Arguments::new()
                .new_id(buffer)
                .int(dmabuf.width as i32)
                .int(dmabuf.height as i32)
                .uint(dmabuf.format.fourcc())
                .uint(0),
        )?;
        self.connection.send(params, 0, Arguments::new())?;
        self.gpu_buffers.insert(buffer);
        Ok(buffer)
    }

    pub fn destroy_gpu_buffer(&mut self, buffer: u32) -> io::Result<()> {
        if self.gpu_buffers.remove(&buffer) {
            self.connection.send(buffer, 0, Arguments::new())?;
        }
        Ok(())
    }

    /// Shows a GPU buffer on `id` with `damage`, asking for a frame
    /// callback like the SHM commits do.
    pub fn commit_gpu_buffer(
        &mut self,
        id: SurfaceId,
        buffer: u32,
        damage: &[Rect],
    ) -> io::Result<()> {
        let wl_surface = self
            .surfaces
            .get(&id)
            .map(|surface| surface.wl_surface)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown surface"))?;
        self.commit_slot(id, wl_surface, buffer, damage)
    }

    /// Whether the compositor granted `crystal_theme_v1` compact layout (`None` before first event).
    pub fn compact(&self) -> Option<bool> {
        self.compact
    }

    /// Whether the compositor granted `crystal_shell_v1` (trusted shell).
    pub fn has_shell(&self) -> bool {
        self.crystal_shell
    }

    /// Sends a raw `crystal_shell_v1` request.
    pub fn shell_request(&mut self, opcode: u16, args: &[WireArg]) -> io::Result<()> {
        if !self.crystal_shell {
            return Ok(());
        }
        let mut arguments = Arguments::new();
        for arg in args {
            arguments = match arg {
                WireArg::Uint(value) => arguments.uint(*value),
                WireArg::Int(value) => arguments.int(*value),
                WireArg::Surface(id) => match self.surfaces.get(id) {
                    Some(surface) => arguments.object(surface.wl_surface),
                    None => return Ok(()),
                },
                WireArg::Str(value) => arguments.string(value),
            };
        }
        self.connection.send(CRYSTAL_SHELL, opcode, arguments)
    }

    /// Moves a shell surface to output position `(x, y)`.
    pub fn set_shell_position(&mut self, id: SurfaceId, x: i32, y: i32) -> io::Result<()> {
        self.shell_request(
            SHELL_REQ_SET_POSITION,
            &[WireArg::Surface(id), WireArg::Int(x), WireArg::Int(y)],
        )
    }

    /// Records a new buffer size for a surface the client sizes itself.
    pub fn resize_surface(&mut self, id: SurfaceId, width: u32, height: u32) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.size = (width, height);
            surface.pending_size = (width, height);
        }
    }

    /// Records the logical size of a surface so `wp_viewport.set_destination`
    /// maps its HiDPI physical buffer cleanly onto logical desktop coordinates.
    pub fn set_surface_logical_size(&mut self, id: SurfaceId, width: u32, height: u32) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.logical_size = (width.max(1), height.max(1));
        }
    }

    /// Most recent scale reported by `wp_fractional_scale_v1` or `wl_output`.
    pub fn output_scale(&self) -> crate::geom::Scale {
        self.output_scale
    }

    /// Applies `wp_viewport.set_destination` (for fractional/HiDPI scaling) or
    /// `wl_surface.set_buffer_scale` (integer fallback) before committing a
    /// buffer of size `(buf_w, buf_h)`.
    fn apply_surface_scale(&mut self, id: SurfaceId, buf_w: u32, buf_h: u32) -> io::Result<()> {
        let Some(surf) = self.surfaces.get_mut(&id) else {
            return Ok(());
        };
        let (lw, lh) = surf.logical_size;
        if let Some(vp_id) = surf.viewport {
            if (buf_w, buf_h) != (lw, lh) && lw > 0 && lh > 0 {
                let target = (lw as i32, lh as i32);
                if surf.viewport_dest_sent != Some(target) {
                    self.connection
                        .send(vp_id, 2, Arguments::new().int(target.0).int(target.1))?;
                    surf.viewport_dest_sent = Some(target);
                }
            } else if surf.viewport_dest_sent.is_some() {
                self.connection
                    .send(vp_id, 2, Arguments::new().int(-1).int(-1))?;
                surf.viewport_dest_sent = None;
            }
        } else if surf.scale.quarters().is_multiple_of(4) {
            let int_scale = u32::from(surf.scale.quarters() / 4).max(1);
            if surf.buffer_scale_sent != int_scale {
                self.connection
                    .send(surf.wl_surface, 8, Arguments::new().int(int_scale as i32))?;
                surf.buffer_scale_sent = int_scale;
            }
        }
        Ok(())
    }

    /// Commits `pixels` to a surface through a one-shot pool that is freed
    /// as soon as the compositor releases it, so nothing stays resident
    /// (the wallpaper, drawn once per change).
    pub fn commit_buffer(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        argb: bool,
        pixels: &[u32],
    ) -> io::Result<()> {
        if width == 0 || height == 0 || pixels.len() != width as usize * height as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid surface buffer dimensions",
            ));
        }
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        let pool_id = self.allocate_id();
        let buffer_id = self.allocate_id();
        let file = crystal_sys::shm::pixel_memfd("crystal-ui-buffer", pixels)?;
        self.connection.send_fd(
            SHM,
            0,
            Arguments::new()
                .new_id(pool_id)
                .int((pixels.len() * 4) as i32),
            file.as_fd(),
        )?;
        self.connection.send(
            pool_id,
            0,
            Arguments::new()
                .new_id(buffer_id)
                .int(0)
                .int(width as i32)
                .int(height as i32)
                .int((width * 4) as i32)
                .uint(u32::from(!argb)),
        )?;
        self.connection.send(pool_id, 1, Arguments::new())?;
        self.ephemeral_buffers.insert(buffer_id);
        self.connection.send(
            wl_surface,
            1,
            Arguments::new().object(buffer_id).int(0).int(0),
        )?;
        self.connection.send(
            wl_surface,
            9,
            Arguments::new()
                .int(0)
                .int(0)
                .int(width as i32)
                .int(height as i32),
        )?;
        self.apply_surface_scale(id, width, height)?;
        self.connection.send(wl_surface, 6, Arguments::new())
    }

    pub fn tokens(&self) -> Tokens {
        self.tokens
    }

    pub fn create_surface(&mut self, id: SurfaceId, spec: &SurfaceSpec) -> io::Result<()> {
        if self.surfaces.contains_key(&id) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "surface id already exists",
            ));
        }
        let wl_surface = self.allocate_id();
        self.connection
            .send(COMPOSITOR, 0, Arguments::new().new_id(wl_surface))?;

        let viewport = if self.viewporter {
            let vp_id = self.allocate_id();
            self.connection.send(
                VIEWPORTER,
                1,
                Arguments::new().new_id(vp_id).object(wl_surface),
            )?;
            Some(vp_id)
        } else {
            None
        };
        let fractional_scale = if self.fractional_scale_manager {
            let fs_id = self.allocate_id();
            self.connection.send(
                FRACTIONAL_SCALE_MANAGER,
                1,
                Arguments::new().new_id(fs_id).object(wl_surface),
            )?;
            self.fractional_scale_to_id.insert(fs_id, id);
            Some(fs_id)
        } else {
            None
        };

        let mut decoration = None;
        let (xdg_surface, xdg_toplevel, xdg_popup, configured) = match &spec.role {
            SurfaceRoleSpec::Toplevel { title, app_id } => {
                let xdg_surface = self.allocate_id();
                let toplevel = self.allocate_id();
                self.connection.send(
                    WM_BASE,
                    2,
                    Arguments::new().new_id(xdg_surface).object(wl_surface),
                )?;
                self.connection
                    .send(xdg_surface, 1, Arguments::new().new_id(toplevel))?;
                self.connection
                    .send(toplevel, 2, Arguments::new().string(title))?;
                self.connection
                    .send(toplevel, 3, Arguments::new().string(app_id))?;
                if let Some((min_w, min_h)) = spec.min_size {
                    self.connection.send(
                        toplevel,
                        8,
                        Arguments::new().int(min_w as i32).int(min_h as i32),
                    )?;
                }
                // Crystal draws the title bar: ask for server-side frames.
                if self.decorations {
                    let object = self.allocate_id();
                    self.connection.send(
                        DECORATION_MANAGER,
                        1,
                        Arguments::new().new_id(object).object(toplevel),
                    )?;
                    self.connection.send(object, 1, Arguments::new().uint(2))?;
                    decoration = Some(object);
                }
                self.connection.send(wl_surface, 6, Arguments::new())?;
                self.xdg_surface_to_id.insert(xdg_surface, id);
                self.toplevel_to_id.insert(toplevel, id);
                (Some(xdg_surface), Some(toplevel), None, false)
            }
            SurfaceRoleSpec::Popup {
                parent,
                anchor_x,
                anchor_y,
                anchor_w,
                anchor_h,
                width,
                height,
            } => {
                let parent_xdg = self
                    .surfaces
                    .get(parent)
                    .and_then(|s| s.xdg_surface)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "popup parent missing xdg_surface")
                    })?;
                let positioner = self.allocate_id();
                let xdg_surface = self.allocate_id();
                let popup = self.allocate_id();
                self.connection
                    .send(WM_BASE, 1, Arguments::new().new_id(positioner))?;
                self.connection.send(
                    positioner,
                    1,
                    Arguments::new().int(*width as i32).int(*height as i32),
                )?;
                self.connection.send(
                    positioner,
                    2,
                    Arguments::new()
                        .int(*anchor_x)
                        .int(*anchor_y)
                        .int((*anchor_w).max(1))
                        .int((*anchor_h).max(1) as i32),
                )?;
                self.connection
                    .send(positioner, 3, Arguments::new().uint(8))?;
                self.connection
                    .send(positioner, 4, Arguments::new().uint(8))?;
                self.connection.send(
                    WM_BASE,
                    2,
                    Arguments::new().new_id(xdg_surface).object(wl_surface),
                )?;
                self.connection.send(
                    xdg_surface,
                    2,
                    Arguments::new()
                        .new_id(popup)
                        .object(parent_xdg)
                        .object(positioner),
                )?;
                self.connection.send(positioner, 0, Arguments::new())?;
                self.connection.send(wl_surface, 6, Arguments::new())?;
                self.xdg_surface_to_id.insert(xdg_surface, id);
                self.popup_to_id.insert(popup, id);
                (Some(xdg_surface), None, Some(popup), false)
            }
            SurfaceRoleSpec::Raw => {
                self.connection.send(wl_surface, 6, Arguments::new())?;
                (None, None, None, true)
            }
            SurfaceRoleSpec::Shell { role, position } => {
                if self.crystal_shell {
                    self.connection.send(
                        CRYSTAL_SHELL,
                        SHELL_REQ_SET_ROLE,
                        Arguments::new().object(wl_surface).uint(*role),
                    )?;
                    self.connection.send(
                        CRYSTAL_SHELL,
                        SHELL_REQ_SET_POSITION,
                        Arguments::new()
                            .object(wl_surface)
                            .int(position.0)
                            .int(position.1),
                    )?;
                }
                (None, None, None, true)
            }
        };

        self.wl_surface_to_id.insert(wl_surface, id);
        self.surfaces.insert(
            id,
            RuntimeSurface {
                wl_surface,
                xdg_surface,
                xdg_toplevel,
                xdg_popup,
                pending_size: spec.initial_size,
                size: spec.initial_size,
                logical_size: spec.initial_size,
                scale: self.output_scale,
                viewport,
                fractional_scale,
                viewport_dest_sent: None,
                buffer_scale_sent: 1,
                configured,
                decoration,
                slots: [None, None],
            },
        );
        Ok(())
    }

    pub fn destroy_surface(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(mut surf) = self.surfaces.remove(&id) else {
            return Ok(());
        };
        if self.pointer_focus == Some(id) {
            self.pointer_focus = None;
        }
        if self.keyboard_focus == Some(id) {
            self.keyboard_focus = None;
        }
        for slot in surf.slots.iter_mut().flatten() {
            self.buffer_to_slot.remove(&slot.buffer_id);
            let _ = self.connection.send(slot.buffer_id, 0, Arguments::new());
            let _ = self.connection.send(slot.pool_id, 1, Arguments::new());
        }
        if let Some(viewport) = surf.viewport {
            let _ = self.connection.send(viewport, 0, Arguments::new());
        }
        if let Some(fs) = surf.fractional_scale {
            self.fractional_scale_to_id.remove(&fs);
            let _ = self.connection.send(fs, 0, Arguments::new());
        }
        // The decoration object goes before its toplevel.
        if let Some(decoration) = surf.decoration {
            let _ = self.connection.send(decoration, 0, Arguments::new());
        }
        if let Some(toplevel) = surf.xdg_toplevel {
            self.toplevel_to_id.remove(&toplevel);
            let _ = self.connection.send(toplevel, 0, Arguments::new());
        }
        if let Some(popup) = surf.xdg_popup {
            self.popup_to_id.remove(&popup);
            let _ = self.connection.send(popup, 0, Arguments::new());
        }
        if let Some(xdg) = surf.xdg_surface {
            self.xdg_surface_to_id.remove(&xdg);
            let _ = self.connection.send(xdg, 0, Arguments::new());
        }
        self.wl_surface_to_id.remove(&surf.wl_surface);
        self.callbacks.retain(|_, sid| *sid != id);
        self.connection.send(surf.wl_surface, 0, Arguments::new())
    }

    pub(crate) fn set_title(&mut self, id: SurfaceId, title: &str) -> io::Result<()> {
        if let Some(toplevel) = self
            .surfaces
            .get(&id)
            .and_then(|surface| surface.xdg_toplevel)
        {
            self.connection
                .send(toplevel, 2, Arguments::new().string(title))?;
        }
        Ok(())
    }

    /// `xdg_toplevel.set_fullscreen` (on the compositor's choice of
    /// output) or `unset_fullscreen`.
    pub(crate) fn set_fullscreen(&mut self, id: SurfaceId, fullscreen: bool) -> io::Result<()> {
        if let Some(toplevel) = self
            .surfaces
            .get(&id)
            .and_then(|surface| surface.xdg_toplevel)
        {
            if fullscreen {
                self.connection
                    .send(toplevel, 11, Arguments::new().object(0))?;
            } else {
                self.connection.send(toplevel, 12, Arguments::new())?;
            }
        }
        Ok(())
    }

    pub fn wl_surface_id(&self, id: SurfaceId) -> Option<u32> {
        self.surfaces.get(&id).map(|s| s.wl_surface)
    }

    pub fn commit_surface_only(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        self.connection.send(wl_surface, 6, Arguments::new())
    }

    pub fn set_glass_regions(&mut self, id: SurfaceId, regions: &[GlassRegion]) -> io::Result<()> {
        if !self.crystal_glass {
            return Ok(());
        }
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        let clipped = if regions.len() > crystal_renderer::MAX_GLASS_REGIONS {
            &regions[..crystal_renderer::MAX_GLASS_REGIONS]
        } else {
            regions
        };
        let encoded = GlassRegion::encode_slice(clipped);
        self.connection.send(
            CRYSTAL_GLASS,
            protocol::GLASS_REQ_SET_REGIONS,
            Arguments::new().object(wl_surface).array(&encoded),
        )
    }

    /// Commits only `damage` rectangles of `pixels` (`width × height`) to
    /// `surface`, reusing double-buffered SHM mappings in place with zero
    /// per-frame `memfd` allocations after warm-up.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_damage(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        argb: bool,
        pixels: &[u32],
        damage: &[Rect],
        opacity: f32,
    ) -> io::Result<()> {
        let expected = width as usize * height as usize;
        if width == 0 || height == 0 || pixels.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid surface buffer dimensions",
            ));
        }
        if damage.is_empty() {
            return Ok(());
        }

        let (wl_surface, chosen_slot) = {
            let surf = self
                .surfaces
                .get_mut(&id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown surface id"))?;

            // Propagate current damage into any existing slot of matching size.
            for slot in surf.slots.iter_mut().flatten() {
                if slot.width == width && slot.height == height && slot.argb == argb {
                    slot.pending_sync.extend(damage.iter().copied());
                }
            }

            // Reuse a released buffer of the right size before touching the
            // other slot: Crystal copies SHM on commit and releases at once,
            // so one buffer per surface is the norm and the second slot is
            // only allocated while a compositor holds the first.
            let slot_idx = surf
                .slots
                .iter()
                .position(|slot| {
                    slot.as_ref().is_some_and(|s| {
                        !s.busy && (s.width, s.height, s.argb) == (width, height, argb)
                    })
                })
                .or_else(|| {
                    surf.slots
                        .iter()
                        .position(|slot| slot.as_ref().is_none_or(|s| !s.busy))
                });
            (surf.wl_surface, slot_idx)
        };

        let buffer_id = if let Some(slot_idx) = chosen_slot {
            self.ensure_slot(id, slot_idx, width, height, argb)?;
            let surf = self.surfaces.get_mut(&id).unwrap();
            let slot = surf.slots[slot_idx].as_mut().unwrap();
            slot.sync_damage(pixels, opacity);
            slot.busy = true;
            slot.buffer_id
        } else {
            // Rare fallback if compositor holds both buffers simultaneously.
            let pool_id = self.allocate_id();
            let buf_id = self.allocate_id();
            let faded;
            let source = if opacity < 1.0 {
                let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
                faded = pixels
                    .iter()
                    .map(|&pixel| scale_premultiplied(pixel, alpha))
                    .collect::<Vec<_>>();
                &faded[..]
            } else {
                pixels
            };
            let file = crystal_sys::shm::pixel_memfd("crystal-ui-ephemeral", source)?;
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool_id).int((expected * 4) as i32),
                file.as_fd(),
            )?;
            self.connection.send(
                pool_id,
                0,
                Arguments::new()
                    .new_id(buf_id)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32)
                    .int((width * 4) as i32)
                    .uint(u32::from(!argb)),
            )?;
            self.connection.send(pool_id, 1, Arguments::new())?;
            self.ephemeral_buffers.insert(buf_id);
            buf_id
        };

        self.apply_surface_scale(id, width, height)?;
        self.commit_slot(id, wl_surface, buffer_id, damage)
    }

    fn ensure_slot(
        &mut self,
        id: SurfaceId,
        slot_idx: usize,
        width: u32,
        height: u32,
        argb: bool,
    ) -> io::Result<()> {
        let needs_alloc = {
            let surf = self.surfaces.get(&id).unwrap();
            surf.slots[slot_idx]
                .as_ref()
                .is_none_or(|s| s.width != width || s.height != height || s.argb != argb)
        };
        if needs_alloc {
            let old_slot = self.surfaces.get_mut(&id).unwrap().slots[slot_idx].take();
            if let Some(old) = old_slot {
                self.buffer_to_slot.remove(&old.buffer_id);
                let _ = self.connection.send(old.buffer_id, 0, Arguments::new());
                let _ = self.connection.send(old.pool_id, 1, Arguments::new());
            }
            let pool_id = self.allocate_id();
            let new_buf_id = self.allocate_id();
            let byte_len = width as usize * height as usize * 4;
            let file = crystal_sys::shm::memfd("crystal-ui-slot")?;
            file.set_len(byte_len as u64)?;
            let mapping = crystal_sys::shm::Mapping::new(file.as_fd(), byte_len, 0)?;
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool_id).int(byte_len as i32),
                file.as_fd(),
            )?;
            self.connection.send(
                pool_id,
                0,
                Arguments::new()
                    .new_id(new_buf_id)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32)
                    .int((width * 4) as i32)
                    .uint(u32::from(!argb)),
            )?;
            let mut pending_sync = DamageList::new();
            pending_sync.push(Rect {
                x: 0,
                y: 0,
                width,
                height,
            });
            let slot = ShmSlot {
                pool_id,
                buffer_id: new_buf_id,
                _file: file,
                mapping,
                width,
                height,
                argb,
                busy: false,
                pending_sync,
                zeroed: true,
            };
            self.buffer_to_slot.insert(new_buf_id, (id, slot_idx));
            self.surfaces.get_mut(&id).unwrap().slots[slot_idx] = Some(slot);
        }

        Ok(())
    }

    /// Paint into a released client-owned buffer. A second slot is only
    /// allocated when the compositor still holds the first.
    pub(crate) fn paint_shm<T>(
        &mut self,
        id: SurfaceId,
        dimensions: (u32, u32),
        argb: bool,
        paint: impl FnOnce(&mut [u32], DamageList, bool) -> T,
    ) -> io::Result<Option<(usize, T)>> {
        let (width, height) = dimensions;
        let slots = &self.surfaces[&id].slots;
        let idle = slots
            .iter()
            .position(|slot| {
                slot.as_ref().is_some_and(|s| {
                    !s.busy && (s.width, s.height, s.argb) == (width, height, argb)
                })
            })
            .or_else(|| {
                slots
                    .iter()
                    .position(|slot| slot.as_ref().is_none_or(|s| !s.busy))
            });
        let Some(index) = idle else { return Ok(None) };
        self.ensure_slot(id, index, width, height, argb)?;
        let slot = self.surfaces.get_mut(&id).unwrap().slots[index]
            .as_mut()
            .unwrap();
        let stale = std::mem::take(&mut slot.pending_sync);
        let zeroed = std::mem::replace(&mut slot.zeroed, false);
        let pixels = slot.mapping.pixels_mut();
        Ok(Some((index, paint(pixels, stale, zeroed))))
    }

    pub(crate) fn present_shm(
        &mut self,
        id: SurfaceId,
        index: usize,
        damage: &[Rect],
    ) -> io::Result<()> {
        let (wl_surface, buffer, buf_w, buf_h) = {
            let surface = self.surfaces.get_mut(&id).unwrap();
            let wl_surface = surface.wl_surface;
            let slot = surface.slots[index].as_mut().unwrap();
            slot.busy = true;
            let buffer = slot.buffer_id;
            let (buf_w, buf_h) = (slot.width, slot.height);
            if let Some(other) = &mut surface.slots[1 - index] {
                other.pending_sync.extend(damage.iter().copied());
            }
            (wl_surface, buffer, buf_w, buf_h)
        };
        self.apply_surface_scale(id, buf_w, buf_h)?;
        self.commit_slot(id, wl_surface, buffer, damage)
    }

    fn commit_slot(
        &mut self,
        id: SurfaceId,
        wl_surface: u32,
        buffer_id: u32,
        damage: &[Rect],
    ) -> io::Result<()> {
        let callback_id = self.allocate_id();
        self.connection.send(
            wl_surface,
            1,
            Arguments::new().object(buffer_id).int(0).int(0),
        )?;
        for rect in damage {
            self.connection.send(
                wl_surface,
                9,
                Arguments::new()
                    .int(rect.x)
                    .int(rect.y)
                    .int(rect.width as i32)
                    .int(rect.height as i32),
            )?;
        }
        self.connection
            .send(wl_surface, 3, Arguments::new().new_id(callback_id))?;
        self.connection.send(wl_surface, 6, Arguments::new())?;
        self.callbacks.insert(callback_id, id);
        Ok(())
    }

    pub fn poll_event(&mut self) -> io::Result<Option<RuntimeEvent>> {
        while let Some(message) = self.connection.try_receive()? {
            if let Some(event) = self.handle(message)? {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }

    /// Blocks in `crystal_sys::poll::wait` until the Wayland socket is readable,
    /// a pending paste has data, one of `extra` is readable, or `timeout` elapses.
    pub fn wait(
        &self,
        extra: &[crystal_sys::fd::BorrowedFd<'_>],
        timeout: Option<Duration>,
    ) -> io::Result<WaitResult> {
        use crystal_sys::poll::PollFd;
        if self.connection.has_buffered_message() {
            return Ok(WaitResult {
                wayland_ready: true,
                timed_out: false,
                extra_ready_mask: 0,
            });
        }
        let max_extra = crystal_sys::poll::MAX_FDS.saturating_sub(3);
        let extra = if extra.len() > max_extra {
            &extra[..max_extra]
        } else {
            extra
        };
        let mut fds = Vec::with_capacity(3 + extra.len());
        fds.push(PollFd::readable(self.connection.as_fd()));
        let paste_idx = if let Some(paste) = &self.pending_paste {
            let idx = fds.len();
            fds.push(PollFd::readable(paste.reader.as_fd()));
            Some(idx)
        } else {
            None
        };
        let drop_idx = if let Some(drop_read) = &self.pending_drop {
            let idx = fds.len();
            fds.push(PollFd::readable(drop_read.reader.as_fd()));
            Some(idx)
        } else {
            None
        };
        let extra_start = fds.len();
        for fd in extra {
            fds.push(PollFd::readable(*fd));
        }
        let ready = crystal_sys::poll::wait(&mut fds, timeout)?;
        let wayland_ready = fds[0].is_ready()
            || paste_idx.is_some_and(|idx| fds[idx].is_ready())
            || drop_idx.is_some_and(|idx| fds[idx].is_ready());
        let mut mask = 0u32;
        for (i, pfd) in fds[extra_start..].iter().enumerate() {
            if pfd.is_ready() && i < 32 {
                mask |= 1u32 << i;
            }
        }
        Ok(WaitResult {
            wayland_ready,
            timed_out: ready == 0,
            extra_ready_mask: mask,
        })
    }

    pub fn set_clipboard_text(&mut self, text: &str) -> io::Result<bool> {
        self.set_clipboard_data(
            &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
            text.as_bytes().to_vec(),
        )
    }

    /// Offers `bytes` as the clipboard selection under each of `mime_types`
    /// (an image as `image/png`, for example).
    pub fn set_clipboard_data(&mut self, mime_types: &[&str], bytes: Vec<u8>) -> io::Result<bool> {
        if !self.data_device {
            return Ok(false);
        }
        let source = self.allocate_id();
        self.connection
            .send(DATA_DEVICE_MANAGER, 0, Arguments::new().new_id(source))?;
        self.connection.register_fd_event(source, 1, 1);
        for mime in mime_types {
            self.connection
                .send(source, 0, Arguments::new().string(mime))?;
        }
        self.connection.send(
            DATA_DEVICE,
            1,
            Arguments::new().object(source).uint(self.last_serial),
        )?;
        self.data_sources.insert(source, bytes);
        Ok(true)
    }

    pub(crate) fn cancel_clipboard(&mut self) {
        self.pending_paste = None;
    }

    pub fn request_clipboard_text(&mut self) -> io::Result<bool> {
        self.cancel_clipboard();
        let Some(offer) = self.selection_offer else {
            return Ok(false);
        };
        let Some(info) = self.data_offers.get(&offer) else {
            return Ok(false);
        };
        let mime_types = &info.mime_types;
        let mime_type = [
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "text/plain",
            "TEXT",
        ]
        .into_iter()
        .find(|candidate| mime_types.iter().any(|mime| mime == candidate));
        let Some(mime_type) = mime_type else {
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

    /// Starts a Wayland `wl_data_device` drag-and-drop operation from `surface`.
    pub fn start_drag(
        &mut self,
        surface: SurfaceId,
        payloads: Vec<(String, Vec<u8>)>,
        actions: u32,
        icon: Option<(u32, u32, &[u32])>,
    ) -> io::Result<bool> {
        if !self.data_device || payloads.is_empty() || self.active_drag_source.is_some() {
            return Ok(false);
        }
        let Some(origin) = self.surfaces.get(&surface).map(|s| s.wl_surface) else {
            return Ok(false);
        };
        let serial = self.last_pointer_button_serial;
        if serial == 0 {
            return Ok(false);
        }
        let source = self.allocate_id();
        self.connection
            .send(DATA_DEVICE_MANAGER, 0, Arguments::new().new_id(source))?;
        self.connection.register_fd_event(source, 1, 1);
        for (mime, _) in &payloads {
            self.connection
                .send(source, 0, Arguments::new().string(mime))?;
        }
        self.connection
            .send(source, 2, Arguments::new().uint(actions.max(1)))?;

        let icon_surface = if let Some((width, height, pixels)) = icon
            && width > 0
            && height > 0
            && pixels.len() == width as usize * height as usize
        {
            let wl_icon = self.allocate_id();
            self.connection
                .send(COMPOSITOR, 0, Arguments::new().new_id(wl_icon))?;
            let size = width as usize * height as usize * 4;
            let file = crystal_sys::shm::pixel_memfd("crystal-dnd-icon", pixels)?;
            let pool_id = self.allocate_id();
            let buffer_id = self.allocate_id();
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool_id).int(size as i32),
                file.as_fd(),
            )?;
            self.connection.send(
                pool_id,
                0,
                Arguments::new()
                    .new_id(buffer_id)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32)
                    .int((width * 4) as i32)
                    .uint(0),
            )?;
            self.connection.send(pool_id, 1, Arguments::new())?;
            self.ephemeral_buffers.insert(buffer_id);
            self.connection
                .send(wl_icon, 1, Arguments::new().object(buffer_id).int(0).int(0))?;
            self.connection.send(
                wl_icon,
                9,
                Arguments::new()
                    .int(0)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32),
            )?;
            self.connection.send(wl_icon, 6, Arguments::new())?;
            Some(wl_icon)
        } else {
            None
        };

        self.connection.send(
            DATA_DEVICE,
            0,
            Arguments::new()
                .object(source)
                .object(origin)
                .object(icon_surface.unwrap_or(0))
                .uint(serial),
        )?;
        self.active_drag_source = Some(ActiveDragSource {
            id: source,
            payloads,
            icon_surface,
            chosen_action: 0,
        });
        Ok(true)
    }

    /// Updates acceptance and DnD actions for the currently hovered drag offer.
    pub fn accept_drag(
        &mut self,
        mime: Option<&str>,
        actions: u32,
        preferred: u32,
    ) -> io::Result<()> {
        let Some(active) = self.active_drag_offer.as_mut() else {
            return Ok(());
        };
        let offer = active.id;
        let serial = active.serial;
        active.accepted_mime = mime.map(str::to_owned);
        self.connection.send(
            offer,
            0,
            Arguments::new().uint(serial).optional_string(mime),
        )?;
        let (acts, pref) = if mime.is_some() && actions != 0 {
            (actions & 7, preferred & actions & 7)
        } else {
            (0, 0)
        };
        self.connection
            .send(offer, 4, Arguments::new().uint(acts).uint(pref))?;
        Ok(())
    }

    /// Drains an in-flight drag-and-drop transfer pipe, finishing the Wayland
    /// offer once EOF is reached.
    pub fn take_drop_data(&mut self) -> io::Result<Option<DropPayload>> {
        let Some(pending) = self.pending_drop.as_mut() else {
            return Ok(None);
        };
        let mut buffer = [0u8; 4096];
        loop {
            match std::io::Read::read(&mut pending.reader, &mut buffer) {
                Ok(0) => {
                    let pending = self.pending_drop.take().unwrap();
                    self.data_offers.remove(&pending.offer);
                    let _ = self.connection.send(pending.offer, 3, Arguments::new());
                    let _ = self.connection.send(pending.offer, 2, Arguments::new());
                    return Ok(Some(DropPayload {
                        surface: pending.surface,
                        x: pending.x,
                        y: pending.y,
                        action: pending.action,
                        mime: pending.mime,
                        bytes: pending.bytes,
                    }));
                }
                Ok(count) => {
                    if pending.bytes.len() + count > 4 * 1024 * 1024 {
                        let pending = self.pending_drop.take().unwrap();
                        self.data_offers.remove(&pending.offer);
                        let _ = self.connection.send(pending.offer, 2, Arguments::new());
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "drop payload exceeds 4 MiB",
                        ));
                    }
                    pending.bytes.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => {
                    let pending = self.pending_drop.take().unwrap();
                    self.data_offers.remove(&pending.offer);
                    let _ = self.connection.send(pending.offer, 2, Arguments::new());
                    return Err(error);
                }
            }
        }
    }

    fn default_surface(&self) -> Option<SurfaceId> {
        if self.surfaces.contains_key(&SurfaceId::PRIMARY) {
            Some(SurfaceId::PRIMARY)
        } else {
            self.surfaces.keys().copied().min()
        }
    }

    fn handle(
        &mut self,
        mut message: crystal_wayland::Message,
    ) -> io::Result<Option<RuntimeEvent>> {
        if let Some(&sid) = self.fractional_scale_to_id.get(&message.sender_id) {
            if message.opcode == 0 {
                let scale_120 = Reader::new(&message.body).uint()?;
                let scale = crate::geom::Scale::from_scale_120(scale_120);
                self.output_scale = scale;
                if let Some(surf) = self.surfaces.get_mut(&sid) {
                    surf.scale = scale;
                }
                return Ok(Some(RuntimeEvent::Scale {
                    surface: sid,
                    scale,
                }));
            }
            return Ok(None);
        }
        if let Some(&sid) = self.popup_to_id.get(&message.sender_id) {
            match message.opcode {
                0 => {
                    let mut reader = Reader::new(&message.body);
                    let _x = reader.int()?;
                    let _y = reader.int()?;
                    let w = reader.int()?.max(1) as u32;
                    let h = reader.int()?.max(1) as u32;
                    if let Some(surf) = self.surfaces.get_mut(&sid) {
                        surf.pending_size = (w, h);
                    }
                    return Ok(None);
                }
                1 => return Ok(Some(RuntimeEvent::PopupDone { surface: sid })),
                _ => {}
            }
        }
        if let Some(&sid) = self.toplevel_to_id.get(&message.sender_id) {
            match message.opcode {
                0 => {
                    let mut reader = Reader::new(&message.body);
                    let width = reader.int()?;
                    let height = reader.int()?;
                    if width > 0
                        && height > 0
                        && let Some(surf) = self.surfaces.get_mut(&sid)
                    {
                        surf.pending_size = (width as u32, height as u32);
                    }
                    return Ok(None);
                }
                1 => return Ok(Some(RuntimeEvent::Close { surface: sid })),
                _ => {}
            }
        }
        if let Some(&sid) = self.xdg_surface_to_id.get(&message.sender_id)
            && message.opcode == 0
        {
            let serial = Reader::new(&message.body).uint()?;
            self.connection
                .send(message.sender_id, 4, Arguments::new().uint(serial))?;
            if let Some(surf) = self.surfaces.get_mut(&sid) {
                surf.size = surf.pending_size;
                surf.configured = true;
                return Ok(Some(RuntimeEvent::Configure {
                    surface: sid,
                    width: surf.size.0,
                    height: surf.size.1,
                }));
            }
            return Ok(None);
        }

        match (message.sender_id, message.opcode) {
            (OUTPUT, 3) if !self.fractional_scale_manager => {
                let factor = Reader::new(&message.body).int()?.max(1) as u32;
                let scale = crate::geom::Scale::from_integer(factor);
                if scale != self.output_scale {
                    self.output_scale = scale;
                    for surf in self.surfaces.values_mut() {
                        surf.scale = scale;
                    }
                    if let Some(surface) = self.default_surface() {
                        return Ok(Some(RuntimeEvent::Scale { surface, scale }));
                    }
                }
            }
            (WM_BASE, 0) => {
                let serial = Reader::new(&message.body).uint()?;
                self.connection
                    .send(WM_BASE, 3, Arguments::new().uint(serial))?;
            }
            (POINTER, 0) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                self.pointer_focus = self.wl_surface_to_id.get(&wl_surface).copied();
                if let Some(surface) = self.pointer_focus {
                    return Ok(Some(RuntimeEvent::PointerEnter { surface, x, y }));
                }
            }
            (POINTER, 1) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let left = self
                    .wl_surface_to_id
                    .get(&wl_surface)
                    .copied()
                    .or(self.pointer_focus);
                self.pointer_focus = None;
                if let Some(surface) = left {
                    return Ok(Some(RuntimeEvent::PointerLeave { surface }));
                }
            }
            (POINTER, 2) => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                if let Some(surface) = self.pointer_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::PointerMotion { surface, x, y }));
                }
            }
            (POINTER, 3) => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                self.last_serial = serial;
                let _time = reader.uint()?;
                let button = reader.uint()?;
                let state = reader.uint()?;
                if state == 1 {
                    self.last_pointer_button_serial = serial;
                }
                if let Some(surface) = self.pointer_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::PointerButton {
                        surface,
                        button,
                        pressed: state == 1,
                    }));
                }
            }
            (POINTER, 4) => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                let axis = reader.uint()?;
                let value = from_fixed(reader.int()?);
                if let Some(surface) = self.pointer_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::PointerAxis {
                        surface,
                        axis,
                        value,
                    }));
                }
            }
            (KEYBOARD, 0) => {
                let mut reader = Reader::new(&message.body);
                let format = reader.uint()?;
                let size = reader.uint()? as usize;
                if let Some(fd) = message.fds.pop()
                    && format == 1
                    && size > 0
                    && size <= 256 * 1024
                {
                    let mut bytes = vec![0u8; size];
                    if crystal_sys::fs::FileExt::read_exact_at(&File::from(fd), &mut bytes, 0)
                        .is_ok()
                    {
                        if let Some(nul) = bytes.iter().position(|&b| b == 0) {
                            bytes.truncate(nul);
                        }
                        if let Ok(text) = std::str::from_utf8(&bytes)
                            && !text.is_empty()
                        {
                            return Ok(Some(RuntimeEvent::Keymap(text.to_owned())));
                        }
                    }
                }
            }
            (TEXT_INPUT, 0) => {
                let wl_surface = Reader::new(&message.body).uint()?;
                self.text_input_surface = self.wl_surface_to_id.get(&wl_surface).copied();
                // The text input starts disabled on each entry.
                self.text_input_sent = None;
            }
            (TEXT_INPUT, 1) => {
                self.text_input_surface = None;
                self.text_input_sent = None;
                self.text_input_pending = TextInputPending::default();
            }
            (TEXT_INPUT, 2) => {
                let mut reader = Reader::new(&message.body);
                let text = reader.string()?.to_owned();
                let begin = reader.int()?;
                self.text_input_pending.preedit = (!text.is_empty()).then(|| {
                    let cursor = usize::try_from(begin)
                        .ok()
                        .filter(|&c| c <= text.len() && text.is_char_boundary(c));
                    (text, cursor)
                });
            }
            (TEXT_INPUT, 3) => {
                let text = Reader::new(&message.body).string()?.to_owned();
                self.text_input_pending.commit = (!text.is_empty()).then_some(text);
            }
            (TEXT_INPUT, 4) => {
                let mut reader = Reader::new(&message.body);
                self.text_input_pending.delete = (reader.uint()?, reader.uint()?);
            }
            (TEXT_INPUT, 5) => {
                let pending = std::mem::take(&mut self.text_input_pending);
                return Ok(Some(RuntimeEvent::TextInput {
                    delete: pending.delete,
                    commit: pending.commit,
                    preedit: pending.preedit,
                }));
            }
            (KEYBOARD, 1) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                self.keyboard_focus = self.wl_surface_to_id.get(&wl_surface).copied();
                if let Some(surface) = self.keyboard_focus {
                    return Ok(Some(RuntimeEvent::KeyboardEnter { surface }));
                }
            }
            (KEYBOARD, 2) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let left = self
                    .wl_surface_to_id
                    .get(&wl_surface)
                    .copied()
                    .or(self.keyboard_focus);
                self.keyboard_focus = None;
                if let Some(surface) = left {
                    return Ok(Some(RuntimeEvent::KeyboardLeave { surface }));
                }
            }
            (KEYBOARD, 3) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let _time = reader.uint()?;
                let key = reader.uint()?;
                let state = reader.uint()?;
                if let Some(surface) = self.keyboard_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::Key {
                        surface,
                        key,
                        pressed: state == 1,
                    }));
                }
            }
            (KEYBOARD, 4) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let depressed = reader.uint()?;
                let latched = reader.uint()?;
                let locked = reader.uint()?;
                let group = reader.uint()?;
                return Ok(Some(RuntimeEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                }));
            }
            (KEYBOARD, 5) => {
                let mut reader = Reader::new(&message.body);
                let rate = reader.int()?;
                let delay = reader.int()?;
                return Ok(Some(RuntimeEvent::RepeatInfo { rate, delay }));
            }
            (DATA_DEVICE, 0) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                self.data_offers.insert(
                    offer,
                    DataOfferInfo {
                        mime_types: Vec::new(),
                        source_actions: 0,
                        chosen_action: 0,
                    },
                );
            }
            (DATA_DEVICE, 1) if self.data_device => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                let offer = reader.uint()?;
                if let Some(previous) = self.active_drag_offer.take()
                    && previous.id != offer
                    && self
                        .pending_drop
                        .as_ref()
                        .is_none_or(|p| p.offer != previous.id)
                {
                    self.data_offers.remove(&previous.id);
                    let _ = self.connection.send(previous.id, 2, Arguments::new());
                }
                if let Some(&surface) = self.wl_surface_to_id.get(&wl_surface) {
                    let (mime_types, source_actions) = if offer != 0 {
                        let info = self.data_offers.get(&offer);
                        let mimes = info.map_or_else(Vec::new, |i| i.mime_types.clone());
                        let actions = info.map_or(0, |i| i.source_actions);
                        self.active_drag_offer = Some(ActiveDragOffer {
                            id: offer,
                            serial,
                            surface,
                            x,
                            y,
                            accepted_mime: None,
                            chosen_action: info.map_or(0, |i| i.chosen_action),
                        });
                        (mimes, actions)
                    } else {
                        (Vec::new(), 0)
                    };
                    return Ok(Some(RuntimeEvent::DragEnter {
                        surface,
                        x,
                        y,
                        mime_types,
                        source_actions,
                    }));
                } else if offer != 0 {
                    self.data_offers.remove(&offer);
                    let _ = self.connection.send(offer, 2, Arguments::new());
                }
            }
            (DATA_DEVICE, 2) if self.data_device => {
                if let Some(active) = self.active_drag_offer.take() {
                    if self
                        .pending_drop
                        .as_ref()
                        .is_none_or(|p| p.offer != active.id)
                    {
                        self.data_offers.remove(&active.id);
                        let _ = self.connection.send(active.id, 2, Arguments::new());
                    }
                    return Ok(Some(RuntimeEvent::DragLeave {
                        surface: active.surface,
                    }));
                }
            }
            (DATA_DEVICE, 3) if self.data_device => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                if let Some(active) = self.active_drag_offer.as_mut() {
                    active.x = x;
                    active.y = y;
                    return Ok(Some(RuntimeEvent::DragMotion {
                        surface: active.surface,
                        x,
                        y,
                    }));
                }
            }
            (DATA_DEVICE, 4) if self.data_device => {
                if let Some(active) = self.active_drag_offer.take() {
                    if let Some(mime) = active.accepted_mime
                        && active.chosen_action != 0
                        && let Ok((reader, writer)) = pipe()
                    {
                        self.connection.send_fd(
                            active.id,
                            1,
                            Arguments::new().string(&mime),
                            writer.as_fd(),
                        )?;
                        drop(writer);
                        self.pending_drop = Some(PendingDrop {
                            offer: active.id,
                            surface: active.surface,
                            x: active.x,
                            y: active.y,
                            action: active.chosen_action,
                            mime,
                            reader,
                            bytes: Vec::new(),
                        });
                    } else {
                        self.data_offers.remove(&active.id);
                        let _ = self.connection.send(active.id, 2, Arguments::new());
                        return Ok(Some(RuntimeEvent::DragLeave {
                            surface: active.surface,
                        }));
                    }
                }
            }
            (DATA_DEVICE, 5) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                let next = (offer != 0).then_some(offer);
                if let Some(previous) = self.selection_offer.take()
                    && Some(previous) != next
                {
                    self.data_offers.remove(&previous);
                    let _ = self.connection.send(previous, 2, Arguments::new());
                }
                self.selection_offer = next;
            }
            (sender, 0) if self.data_offers.contains_key(&sender) => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.mime_types.push(mime_type);
                }
            }
            (sender, 1) if self.data_offers.contains_key(&sender) => {
                let actions = Reader::new(&message.body).uint()?;
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.source_actions = actions;
                }
            }
            (sender, 2) if self.data_offers.contains_key(&sender) => {
                let action = Reader::new(&message.body).uint()?;
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.chosen_action = action;
                }
                if let Some(active) = self.active_drag_offer.as_mut()
                    && active.id == sender
                {
                    active.chosen_action = action;
                }
            }
            (sender, opcode)
                if self
                    .active_drag_source
                    .as_ref()
                    .is_some_and(|src| src.id == sender) =>
            {
                match opcode {
                    0 | 3 => {}
                    1 => {
                        let mime_type = Reader::new(&message.body).string()?.to_owned();
                        let fd = message.fds.pop().ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "drag send missing fd")
                        })?;
                        if let Some(src) = &self.active_drag_source
                            && let Some((_, bytes)) =
                                src.payloads.iter().find(|(m, _)| m == &mime_type)
                        {
                            let bytes = bytes.clone();
                            std::thread::spawn(move || {
                                let mut destination = File::from(fd);
                                let _ = destination.write_all(&bytes);
                            });
                        }
                    }
                    2 => {
                        if let Some(src) = self.active_drag_source.take() {
                            let _ = self.connection.send(src.id, 1, Arguments::new());
                            if let Some(icon) = src.icon_surface {
                                let _ = self.connection.send(icon, 0, Arguments::new());
                            }
                            return Ok(Some(RuntimeEvent::DragFinished {
                                cancelled: true,
                                action: 0,
                            }));
                        }
                    }
                    4 => {
                        if let Some(src) = self.active_drag_source.take() {
                            let _ = self.connection.send(src.id, 1, Arguments::new());
                            if let Some(icon) = src.icon_surface {
                                let _ = self.connection.send(icon, 0, Arguments::new());
                            }
                            return Ok(Some(RuntimeEvent::DragFinished {
                                cancelled: false,
                                action: src.chosen_action,
                            }));
                        }
                    }
                    5 => {
                        let action = Reader::new(&message.body).uint()?;
                        if let Some(src) = self.active_drag_source.as_mut() {
                            src.chosen_action = action;
                        }
                    }
                    _ => {}
                }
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
            (sender, 0) if self.buffer_to_slot.contains_key(&sender) => {
                if let Some(&(sid, slot_idx)) = self.buffer_to_slot.get(&sender)
                    && let Some(surf) = self.surfaces.get_mut(&sid)
                    && let Some(slot) = surf.slots[slot_idx].as_mut()
                {
                    slot.busy = false;
                }
            }
            (sender, 0) if self.gpu_buffers.contains(&sender) => {
                return Ok(Some(RuntimeEvent::BufferReleased { buffer: sender }));
            }
            (sender, 0) if self.ephemeral_buffers.remove(&sender) => {
                self.connection.send(sender, 0, Arguments::new())?;
            }
            (sender, 0) if self.callbacks.contains_key(&sender) => {
                if let Some(surface) = self.callbacks.remove(&sender) {
                    return Ok(Some(RuntimeEvent::Frame { surface }));
                }
            }
            // Events name only this client's own surfaces; anything else is
            // dropped (snapshots) or answered `unknown` (actions).
            (CRYSTAL_A11Y, protocol::A11Y_EVT_SUBSCRIBE) if self.a11y => {
                let mut reader = Reader::new(&message.body);
                let wl_surface = reader.uint()?;
                let on = reader.uint()? != 0;
                if let Some(&surface) = self.wl_surface_to_id.get(&wl_surface) {
                    return Ok(Some(RuntimeEvent::A11ySubscribe { surface, on }));
                }
            }
            (CRYSTAL_A11Y, protocol::A11Y_EVT_SNAPSHOT_REQUEST) if self.a11y => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                if let Some(&surface) = self.wl_surface_to_id.get(&wl_surface) {
                    return Ok(Some(RuntimeEvent::A11ySnapshotRequest { serial, surface }));
                }
            }
            (CRYSTAL_A11Y, protocol::A11Y_EVT_PERFORM) if self.a11y => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let lo = reader.uint()?;
                let hi = reader.uint()?;
                let generation_lo = reader.uint()?;
                let generation_hi = reader.uint()?;
                let action = reader.uint()?;
                let value = reader.string()?.to_owned();
                return Ok(Some(RuntimeEvent::A11yPerform {
                    serial,
                    surface: self.wl_surface_to_id.get(&wl_surface).copied(),
                    node: u64::from(hi) << 32 | u64::from(lo),
                    generation: u64::from(generation_hi) << 32 | u64::from(generation_lo),
                    action,
                    value,
                }));
            }
            (CRYSTAL_SHELL, opcode) if self.crystal_shell => {
                return Ok(Some(RuntimeEvent::Protocol {
                    opcode,
                    body: std::mem::take(&mut message.body),
                }));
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
                    return Ok(Some(RuntimeEvent::Theme {
                        surface: None,
                        tokens,
                    }));
                }
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_SURFACE_TOKENS) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let wl_surface = reader.uint()?;
                let wire = crystal_renderer::ThemeWire {
                    side: reader.uint()?,
                    k: reader.uint()?,
                    luma: reader.uint()?,
                    accent: reader.uint()?,
                    flags: reader.uint()?,
                };
                if let Some(&sid) = self.wl_surface_to_id.get(&wl_surface)
                    && let Some(tokens) = wire.to_tokens()
                {
                    return Ok(Some(RuntimeEvent::Theme {
                        surface: Some(sid),
                        tokens,
                    }));
                }
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_LAYOUT) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let compact = match reader.uint()? {
                    protocol::LAYOUT_DESKTOP => false,
                    protocol::LAYOUT_COMPACT => true,
                    _ => return Ok(None),
                };
                if self.compact != Some(compact) {
                    self.compact = Some(compact);
                    return Ok(Some(RuntimeEvent::Layout { compact }));
                }
            }
            _ => {}
        }
        Ok(None)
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
        let xml = std::fs::read_to_string(root.join("crystal_a11y_v1.xml")).unwrap();
        let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
        let provider = &interfaces[0];
        assert_eq!(provider.name, "crystal_a11y_provider_v1");
        assert_eq!(provider.version, protocol::A11Y_PROVIDER_VERSION);
        let names = |messages: &[crystal_protocol_gen::Message]| {
            messages
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.clone()))
                .collect::<Vec<_>>()
        };
        let owned = |table: &[(u16, &str)]| {
            table
                .iter()
                .map(|&(i, name)| (i, name.to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&provider.requests), owned(protocol::A11Y_REQUESTS));
        assert_eq!(names(&provider.events), owned(protocol::A11Y_EVENTS));
    }
}
