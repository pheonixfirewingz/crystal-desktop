//! Desktop window switching (`plan/design.md`, "Window switcher
//! and overview"): the `Alt+Tab` switcher and the overview (`Super+Tab`).
//!
//! Both live in the compositor, beside the phone switcher, because only the
//! compositor holds the windows' pixels. SHM thumbnails are scaled from a
//! window's committed frame when the view opens and again only when that
//! window commits a new frame while the view is open, so the thumbnails
//! are live but an idle desktop costs nothing. GPU (dma-buf) windows are
//! sampled directly from their imported textures on the GPU, falling back
//! to their glyph on a plain card on software renderers. Every thumbnail
//! and buffer reference is freed when the view closes.

use crate::inner::HeldPixels;
use crate::phone::{CardDmabuf, SceneCard, SceneText, SceneWorkspace, SwitcherScene, app_name};
use crate::wm::{FRAME_INTERVAL, WindowId, ease_out};
use crystal_renderer::{Rect, Theme};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `Alt+Tab` shows nothing until it is held this long, so a quick
/// `Alt+Tab` flips to the previous window without a flash.
pub const ALT_TAB_DELAY: Duration = Duration::from_millis(120);
/// Duration of the `Alt+Tab` reveal animation when animations are enabled.
pub const ALT_TAB_REVEAL: Duration = Duration::from_millis(Theme::ANIMATION_FAST_MS);
/// Duration of the overview open animation when animations are enabled.
pub const OVERVIEW_OPEN: Duration = Duration::from_millis(Theme::ANIMATION_BASE_MS);
/// The most windows either view lists. Only cards on screen hold a
/// thumbnail, so memory is bounded by the screen, not by this.
pub const MAX_WINDOWS: usize = 128;
/// A window that keeps drawing has its thumbnail cut again at most this
/// often (a playing video would otherwise be rescaled every frame).
const THUMB_INTERVAL: Duration = Duration::from_millis(100);
/// Most workspaces (`wm::WORKSPACE_COUNT`).
const WORKSPACES: u8 = 9;
/// Height of the glyph-and-name label above each card, and its gap.
const LABEL: i32 = 16 + 8;
const ALT_TAB_HEIGHT: u32 = 200;
const ALT_TAB_MIN_WIDTH: u32 = 140;
const ALT_TAB_MAX_WIDTH: u32 = 340;
const ALT_TAB_GAP: u32 = 32;
const MARGIN: i32 = 48;
/// The desktop cards along the bottom (Task View): their height is an
/// eighth of the output, within these bounds.
const TILE_MIN_HEIGHT: u32 = 72;
const TILE_MAX_HEIGHT: u32 = 120;
const TILE_GAP: u32 = 24;
/// The "Desktop N" label above each desktop card, and its gap.
const TILE_LABEL: i32 = 16 + 8;
/// Padding of the band the desktop cards sit on.
const BAND_PAD: u32 = 20;
const SEARCH_TOP: i32 = 28;
const SEARCH_WIDTH: u32 = 320;
const SEARCH_HEIGHT: u32 = 36;
const GRID_GAP: u32 = 40;
const MAX_CARD_WIDTH: u32 = 720;
/// Travel under which a press and release count as a click.
const CLICK_SLOP: f64 = 6.0;
const MAX_QUERY: usize = 64;

pub const NEW_DESKTOP: &str = "New desktop";
pub const NO_WINDOWS: &str = "No windows on this desktop";
pub const NO_MATCHES: &str = "No windows match";

/// One window as the views need it, most recently used first.
pub struct WindowSource<'a> {
    pub id: WindowId,
    pub app_id: &'a str,
    pub title: &'a str,
    pub pixels: HeldPixels,
    pub buffer_size: (u32, u32),
    pub argb: bool,
    pub dmabuf: Option<CardDmabuf>,
    pub workspace: u8,
    /// The window's frame on screen (logical pixels).
    pub frame: Rect,
}

/// A window and its thumbnail, cut at the size it is drawn.
struct Thumb {
    id: WindowId,
    app_id: String,
    title: String,
    name: String,
    workspace: u8,
    frame: Rect,
    /// The committed frame the thumbnail came from; a different one means
    /// the window drew since.
    source: HeldPixels,
    source_size: (u32, u32),
    argb: bool,
    dmabuf: Option<CardDmabuf>,
    pixels: Arc<[u32]>,
    size: (u32, u32),
    /// The window drew since `pixels` were cut.
    stale: bool,
    /// When `pixels` were last cut again for a new frame.
    recut_at: Option<Instant>,
}

impl Thumb {
    fn new(window: &WindowSource<'_>) -> Self {
        Self {
            id: window.id,
            app_id: window.app_id.to_owned(),
            title: window.title.to_owned(),
            name: app_name(window.app_id, window.title),
            workspace: window.workspace,
            frame: window.frame,
            source: window.pixels.clone(),
            source_size: window.buffer_size,
            argb: window.argb,
            dmabuf: window.dmabuf.clone(),
            pixels: Arc::from(Vec::new()),
            size: (0, 0),
            stale: false,
            recut_at: None,
        }
    }

    /// Takes the window's current state. Returns whether anything drawn
    /// changed.
    fn update(&mut self, window: &WindowSource<'_>) -> bool {
        let mut changed = false;
        if self.title != window.title || self.app_id != window.app_id {
            self.title = window.title.to_owned();
            self.app_id = window.app_id.to_owned();
            self.name = app_name(window.app_id, window.title);
            changed = true;
        }
        if self.workspace != window.workspace || self.frame != window.frame {
            self.workspace = window.workspace;
            self.frame = window.frame;
            changed = true;
        }
        if self.dmabuf != window.dmabuf {
            self.dmabuf = window.dmabuf.clone();
            if self.dmabuf.is_some() {
                self.pixels = Arc::from(Vec::new());
            }
            changed = true;
        }
        if !self.source.same(&window.pixels) || self.source_size != window.buffer_size {
            let resized = self.source_size != window.buffer_size;
            self.source = window.pixels.clone();
            self.source_size = window.buffer_size;
            self.argb = window.argb;
            // A new frame is cut by `recut`, at most every
            // `THUMB_INTERVAL`; a new size may change the card's aspect,
            // so it is cut when the view lays out again.
            if resized {
                let size = self.size;
                self.size = (0, 0);
                self.cut(size);
                changed = true;
            } else {
                self.stale = true;
            }
        }
        changed
    }

    /// When the stale thumbnail may be cut again, if it is stale and shown.
    fn recut_due(&self) -> Option<Instant> {
        (self.stale && self.size != (0, 0) && self.dmabuf.is_none()).then(|| {
            self.recut_at
                .map_or(Instant::now(), |at| at + THUMB_INTERVAL)
        })
    }

    /// Cuts a stale thumbnail from the window's latest frame once
    /// `THUMB_INTERVAL` has passed. Returns whether its pixels changed.
    fn recut(&mut self, now: Instant) -> bool {
        let waiting = self.recut_at.is_some_and(|at| now < at + THUMB_INTERVAL);
        if self.recut_due().is_none() || waiting {
            return false;
        }
        let size = self.size;
        self.size = (0, 0);
        self.cut(size);
        self.recut_at = Some(now);
        true
    }

    /// Scales the source to `size` unless it already is that size. A
    /// dma-buf window is sampled directly on the GPU, so it skips CPU
    /// scaling.
    fn cut(&mut self, size: (u32, u32)) {
        if self.size == size {
            return;
        }
        self.size = size;
        self.stale = false;
        let (width, height) = self.source_size;
        self.pixels =
            if self.dmabuf.is_some() || size.0 == 0 || size.1 == 0 || width == 0 || height == 0 {
                Arc::from(Vec::new())
            } else {
                let source = self.source.whole();
                if source.len() == width as usize * height as usize {
                    crystal_renderer::scale_pixels(
                        &source, width, height, size.0, size.1, self.argb,
                    )
                    .into()
                } else {
                    Arc::from(Vec::new())
                }
            };
    }

    /// The window's aspect as width over height.
    fn aspect(&self) -> f64 {
        let (width, height) = if self.source_size.0 > 0 && self.source_size.1 > 0 {
            self.source_size
        } else {
            (self.frame.width, self.frame.height)
        };
        if width == 0 || height == 0 {
            16.0 / 10.0
        } else {
            (f64::from(width) / f64::from(height)).clamp(0.25, 4.0)
        }
    }

    fn scene_card(&self, rect: Rect, ring: bool) -> SceneCard {
        SceneCard {
            rect,
            size: self.size,
            pixels: Arc::clone(&self.pixels),
            dmabuf: self.dmabuf.clone(),
            app_id: self.app_id.clone(),
            name: self.name.clone(),
            ring,
            plate: false,
        }
    }
}

/// Brings `thumbs` in line with `windows`: updates, drops, and (when
/// `adopt`) adds. Returns whether anything drawn changed.
fn sync_thumbs(thumbs: &mut Vec<Thumb>, windows: &[WindowSource<'_>], adopt: bool) -> bool {
    let before = thumbs.len();
    thumbs.retain(|thumb| windows.iter().any(|window| window.id == thumb.id));
    let mut changed = thumbs.len() != before;
    for window in windows {
        if let Some(thumb) = thumbs.iter_mut().find(|thumb| thumb.id == window.id) {
            changed |= thumb.update(window);
        } else if adopt && thumbs.len() < MAX_WINDOWS {
            thumbs.push(Thumb::new(window));
            changed = true;
        }
    }
    changed
}

/// Cuts the stale thumbnails that are due. Returns whether any changed.
fn recut_thumbs(thumbs: &mut [Thumb], now: Instant) -> bool {
    thumbs
        .iter_mut()
        .fold(false, |changed, thumb| thumb.recut(now) | changed)
}

/// The earliest stale thumbnail's due time.
fn next_recut(thumbs: &[Thumb]) -> Option<Instant> {
    thumbs.iter().filter_map(Thumb::recut_due).min()
}

fn contains(rect: Rect, x: f64, y: f64) -> bool {
    x >= f64::from(rect.x)
        && x < f64::from(rect.x + rect.width as i32)
        && y >= f64::from(rect.y)
        && y < f64::from(rect.y + rect.height as i32)
}

/// The largest size with `aspect` that fits `(width, height)`.
fn fit(aspect: f64, width: u32, height: u32) -> (u32, u32) {
    let by_height = (f64::from(height) * aspect).round() as u32;
    if by_height <= width {
        (by_height.max(1), height.max(1))
    } else {
        (
            width.max(1),
            (f64::from(width) / aspect).round().max(1.0) as u32,
        )
    }
}

const KEY_ESC: u32 = 1;
const KEY_BACKSPACE: u32 = 14;
const KEY_TAB: u32 = 15;
const KEY_ENTER: u32 = 28;
const KEY_KPENTER: u32 = 96;
const KEY_UP: u32 = 103;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;
const KEY_DOWN: u32 = 108;
const KEY_DELETE: u32 = 111;

/// What the compositor does after a view handled input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewAction {
    None,
    /// Close the view and give the keyboard back to the window it took it
    /// from.
    Cancel,
    /// Close the view and bring this window to the front.
    Activate(WindowId),
    /// Ask this window to close; the view stays open.
    CloseWindow(WindowId),
    /// Move this window to workspace `n` (0-based); the view stays open.
    MoveWindow(WindowId, u8),
    /// Show workspace `n` (0-based) behind the view; it stays open.
    Workspace(u8),
}

fn lerp_i32(from: i32, to: i32, t: f32) -> i32 {
    (from as f32 + (to - from) as f32 * t).round() as i32
}

fn lerp_u32(from: u32, to: u32, t: f32) -> u32 {
    (from as f32 + (to as f32 - from as f32) * t)
        .round()
        .max(1.0) as u32
}

fn lerp_rect(from: Rect, to: Rect, t: f32) -> Rect {
    Rect {
        x: lerp_i32(from.x, to.x, t),
        y: lerp_i32(from.y, to.y, t),
        width: lerp_u32(from.width, to.width, t),
        height: lerp_u32(from.height, to.height, t),
    }
}

/// Scales `rect` around its centre by `scale` and shifts it vertically by `dy`.
fn settle_rect(rect: Rect, scale: f32, dy: i32) -> Rect {
    let width = (rect.width as f32 * scale).round().max(1.0) as u32;
    let height = (rect.height as f32 * scale).round().max(1.0) as u32;
    Rect {
        x: rect.x + (rect.width as i32 - width as i32) / 2,
        y: rect.y + (rect.height as i32 - height as i32) / 2 + dy,
        width,
        height,
    }
}

/// The `Alt+Tab` switcher: a centred row of window thumbnails, most
/// recently used first. Releasing Alt opens the selected window.
pub struct AltTab {
    thumbs: Vec<Thumb>,
    selected: usize,
    output: (u32, u32),
    opened: Instant,
    animations: bool,
    /// The row has been reported visible (see [`Self::tick`]).
    revealed: bool,
    /// The reveal animation has reached its resting state.
    settled: bool,
}

impl AltTab {
    /// Opens with `windows` (most recent first). The first `Alt+Tab`
    /// selects the previous window; with Shift, the least recent.
    pub fn open(
        windows: &[WindowSource<'_>],
        output: (u32, u32),
        backward: bool,
        animations: bool,
        now: Instant,
    ) -> Self {
        let mut this = Self {
            thumbs: Vec::new(),
            selected: 0,
            output,
            opened: now,
            animations,
            revealed: false,
            settled: !animations,
        };
        sync_thumbs(&mut this.thumbs, windows, true);
        this.cut();
        this.step(if backward { -1 } else { 1 });
        this
    }

    pub fn selected(&self) -> Option<WindowId> {
        self.thumbs.get(self.selected).map(|thumb| thumb.id)
    }

    pub fn len(&self) -> usize {
        self.thumbs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.thumbs.is_empty()
    }

    /// Moves the selection by one, wrapping around. The row scrolls to
    /// keep it on screen, so cards that come into view are cut.
    pub fn step(&mut self, delta: i32) {
        if self.thumbs.len() > 1 && delta != 0 {
            let len = self.thumbs.len() as i32;
            self.selected = (self.selected as i32 + delta.signum()).rem_euclid(len) as usize;
            self.cut();
        }
    }

    /// Whether the row is on screen yet (`ALT_TAB_DELAY` after opening).
    pub fn visible(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) >= ALT_TAB_DELAY
    }

    fn reveal_end(&self) -> Instant {
        self.opened + ALT_TAB_DELAY + ALT_TAB_REVEAL
    }

    fn reveal_progress(&self, now: Instant) -> f32 {
        if !self.animations || self.settled {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.opened + ALT_TAB_DELAY);
        ease_out((elapsed.as_secs_f32() / ALT_TAB_REVEAL.as_secs_f32()).clamp(0.0, 1.0))
    }

    /// When the next animation frame, reveal, or thumbnail cut is due, if
    /// any.
    pub fn wake_at(&self, now: Instant) -> Option<Instant> {
        if !self.revealed {
            return Some((self.opened + ALT_TAB_DELAY).max(now));
        }
        if !self.settled {
            return Some((now + FRAME_INTERVAL).min(self.reveal_end()));
        }
        next_recut(&self.thumbs).map(|due| due.max(now))
    }

    /// Advances the reveal timer and animation. Returns whether the scene
    /// changed without input.
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.revealed {
            if self.visible(now) {
                self.revealed = true;
                if !self.animations || now >= self.reveal_end() {
                    self.settled = true;
                }
                return true;
            }
            return false;
        }
        if !self.settled {
            if now >= self.reveal_end() {
                self.settled = true;
            }
            return true;
        }
        recut_thumbs(&mut self.thumbs, now)
    }

    /// Card width at full height, by the window's aspect.
    fn natural_width(thumb: &Thumb) -> u32 {
        ((f64::from(ALT_TAB_HEIGHT) * thumb.aspect()).round() as u32)
            .clamp(ALT_TAB_MIN_WIDTH, ALT_TAB_MAX_WIDTH)
    }

    /// Every card's rectangle. The row shrinks to fit the output (down to
    /// 40%), then scrolls to keep the selected card on screen.
    fn layout(&self) -> Vec<Rect> {
        let widths: Vec<u32> = self.thumbs.iter().map(Self::natural_width).collect();
        let natural =
            widths.iter().sum::<u32>() + ALT_TAB_GAP * widths.len().saturating_sub(1) as u32;
        let room = self.output.0.saturating_sub(2 * MARGIN as u32).max(1);
        let factor = (f64::from(room) / f64::from(natural.max(1))).clamp(0.4, 1.0);
        let scaled = |v: u32| ((f64::from(v) * factor).round() as u32).max(1);
        let height = scaled(ALT_TAB_HEIGHT);
        let gap = scaled(ALT_TAB_GAP);
        let total = widths.iter().map(|&w| scaled(w)).sum::<u32>()
            + gap * widths.len().saturating_sub(1) as u32;
        let y = (self.output.1 as i32 - height as i32 - LABEL) / 2 + LABEL;
        let mut x = (self.output.0 as i32 - total as i32) / 2;
        let mut rects: Vec<Rect> = widths
            .iter()
            .map(|&w| {
                let rect = Rect {
                    x,
                    y,
                    width: scaled(w),
                    height,
                };
                x += (scaled(w) + gap) as i32;
                rect
            })
            .collect();
        if let Some(selected) = rects.get(self.selected).copied() {
            let right = self.output.0 as i32 - MARGIN;
            let shift = if selected.x < MARGIN {
                MARGIN - selected.x
            } else if selected.x + selected.width as i32 > right {
                right - (selected.x + selected.width as i32)
            } else {
                0
            };
            for rect in &mut rects {
                rect.x += shift;
            }
        }
        rects
    }

    /// Cuts the thumbnails on screen at their card size and drops the
    /// pixels of those scrolled off it.
    fn cut(&mut self) {
        let rects = self.layout();
        let width = self.output.0 as i32;
        for (thumb, rect) in self.thumbs.iter_mut().zip(rects) {
            let shown = rect.x < width && rect.x + rect.width as i32 > 0;
            thumb.cut(if shown {
                (rect.width, rect.height)
            } else {
                (0, 0)
            });
        }
    }

    /// Takes the windows' current frames and titles; windows that went
    /// away lose their card. Returns whether the scene changed.
    pub fn refresh(&mut self, windows: &[WindowSource<'_>], now: Instant) -> bool {
        let selected = self.selected();
        let mut changed = sync_thumbs(&mut self.thumbs, windows, false);
        if changed {
            self.selected = selected
                .and_then(|id| self.thumbs.iter().position(|t| t.id == id))
                .unwrap_or(0)
                .min(self.thumbs.len().saturating_sub(1));
            self.cut();
        }
        changed |= recut_thumbs(&mut self.thumbs, now);
        changed
    }

    pub fn scene(&self, now: Instant) -> Option<SwitcherScene> {
        if !self.visible(now) {
            return None;
        }
        let progress = self.reveal_progress(now);
        let rects: Vec<Rect> = self
            .layout()
            .into_iter()
            .map(|rect| {
                if progress < 1.0 {
                    settle_rect(
                        rect,
                        0.96 + 0.04 * progress,
                        ((1.0 - progress) * 14.0).round() as i32,
                    )
                } else {
                    rect
                }
            })
            .collect();
        let cards = self
            .thumbs
            .iter()
            .zip(&rects)
            .enumerate()
            .filter(|(_, (_, rect))| {
                rect.x < self.output.0 as i32 && rect.x + rect.width as i32 > 0
            })
            .map(|(index, (thumb, rect))| SceneCard {
                plate: index == self.selected,
                ..thumb.scene_card(*rect, false)
            })
            .collect();
        let bottom = rects
            .first()
            .map_or(self.output.1 as i32 / 2, |r| r.y + r.height as i32);
        let text = self.thumbs.get(self.selected).map_or_else(
            || "No open windows".to_owned(),
            |thumb| {
                if thumb.title.is_empty() {
                    thumb.name.clone()
                } else {
                    thumb.title.clone()
                }
            },
        );
        Some(SwitcherScene {
            cards,
            texts: vec![SceneText {
                x: None,
                y: bottom + 24,
                text,
                size: 15,
                strong: true,
                max_width: self.output.0.saturating_sub(2 * MARGIN as u32),
            }],
            workspaces: Vec::new(),
            search: None,
            band: None,
        })
    }

    fn card_at(&self, x: f64, y: f64) -> Option<usize> {
        self.layout().iter().position(|&rect| contains(rect, x, y))
    }

    /// Hovering selects. Returns whether the selection changed.
    pub fn motion(&mut self, x: f64, y: f64) -> bool {
        match self.card_at(x, y) {
            Some(index) if index != self.selected => {
                self.selected = index;
                true
            }
            _ => false,
        }
    }

    /// A click opens the card under it; elsewhere it cancels.
    pub fn press(&mut self, x: f64, y: f64) -> ViewAction {
        match self.card_at(x, y) {
            Some(index) => ViewAction::Activate(self.thumbs[index].id),
            None => ViewAction::Cancel,
        }
    }

    /// Keys while Alt is held (evdev codes).
    pub fn key(&mut self, key: u32, shift: bool) -> ViewAction {
        match key {
            KEY_TAB => {
                self.step(if shift { -1 } else { 1 });
                ViewAction::None
            }
            KEY_RIGHT => {
                self.step(1);
                ViewAction::None
            }
            KEY_LEFT => {
                self.step(-1);
                ViewAction::None
            }
            KEY_ESC => ViewAction::Cancel,
            KEY_ENTER | KEY_KPENTER => self
                .selected()
                .map_or(ViewAction::Cancel, ViewAction::Activate),
            KEY_DELETE => self
                .selected()
                .map_or(ViewAction::None, ViewAction::CloseWindow),
            _ => ViewAction::None,
        }
    }

    /// Alt went up: open the selected window.
    pub fn release(&self) -> ViewAction {
        self.selected()
            .map_or(ViewAction::Cancel, ViewAction::Activate)
    }
}

/// A press on a card that may become a drag.
#[derive(Clone, Copy)]
struct Press {
    card: usize,
    x: f64,
    y: f64,
    dragging: bool,
}

/// What the overview lays out this frame.
struct Layout {
    tiles: Vec<(u8, Rect)>,
    /// The band along the bottom the desktop cards sit on.
    band: Rect,
    /// Shown only while there is a search.
    search: Option<Rect>,
    grid: Rect,
    /// `(thumb index, card rect)`.
    cards: Vec<(usize, Rect)>,
    columns: usize,
}

impl Layout {
    const NOWHERE: Rect = Rect {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };
    /// Before the first layout.
    const EMPTY: Self = Self {
        tiles: Vec::new(),
        band: Self::NOWHERE,
        search: None,
        grid: Self::NOWHERE,
        cards: Vec::new(),
        columns: 1,
    };
}

/// The overview: every workspace along the top, a search field, and the
/// windows of the active workspace (or every window that matches the
/// search) in a grid below.
pub struct Overview {
    thumbs: Vec<Thumb>,
    /// Laid out again only when what it depends on changes (windows,
    /// search, workspaces), not on every motion.
    layout: Layout,
    active: u8,
    occupancy: u16,
    output: (u32, u32),
    query: String,
    /// Keyboard or hover selection among the shown cards.
    selected: Option<usize>,
    press: Option<Press>,
    pointer: (f64, f64),
    animations: bool,
    opened: Instant,
    /// The open animation has reached its resting state.
    settled: bool,
}

impl Overview {
    pub fn open(
        windows: &[WindowSource<'_>],
        active: u8,
        occupancy: u16,
        output: (u32, u32),
        animations: bool,
        now: Instant,
    ) -> Self {
        let mut this = Self {
            thumbs: Vec::new(),
            layout: Layout::EMPTY,
            active,
            occupancy,
            output,
            query: String::new(),
            selected: None,
            press: None,
            pointer: (0.0, 0.0),
            animations,
            opened: now,
            settled: !animations,
        };
        sync_thumbs(&mut this.thumbs, windows, true);
        this.cut();
        this
    }

    fn open_end(&self) -> Instant {
        self.opened + OVERVIEW_OPEN
    }

    fn open_progress(&self, now: Instant) -> f32 {
        if !self.animations || self.settled {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.opened);
        ease_out((elapsed.as_secs_f32() / OVERVIEW_OPEN.as_secs_f32()).clamp(0.0, 1.0))
    }

    /// When the next animation frame or thumbnail cut is due, if any.
    pub fn wake_at(&self, now: Instant) -> Option<Instant> {
        if !self.settled {
            return Some((now + FRAME_INTERVAL).min(self.open_end()));
        }
        next_recut(&self.thumbs).map(|due| due.max(now))
    }

    /// Advances the open animation and cuts due thumbnails. Returns
    /// whether the scene changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.settled {
            return recut_thumbs(&mut self.thumbs, now);
        }
        if now >= self.open_end() {
            self.settled = true;
        }
        true
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Takes the windows' current state, the active workspace, and the
    /// occupied workspaces. Returns whether the scene changed.
    pub fn refresh(
        &mut self,
        windows: &[WindowSource<'_>],
        active: u8,
        occupancy: u16,
        now: Instant,
    ) -> bool {
        let shown = self.shown_ids();
        let mut changed = sync_thumbs(&mut self.thumbs, windows, true);
        if self.active != active || self.occupancy != occupancy {
            self.active = active;
            self.occupancy = occupancy;
            changed = true;
        }
        if changed {
            if self.shown_ids() != shown {
                self.selected = None;
                self.press = None;
            }
            self.cut();
        }
        changed |= recut_thumbs(&mut self.thumbs, now);
        changed
    }

    fn matches(&self, thumb: &Thumb) -> bool {
        if self.query.is_empty() {
            return thumb.workspace == self.active;
        }
        let query = self.query.to_lowercase();
        thumb.title.to_lowercase().contains(&query)
            || thumb.name.to_lowercase().contains(&query)
            || thumb.app_id.to_lowercase().contains(&query)
    }

    fn shown(&self) -> Vec<usize> {
        (0..self.thumbs.len())
            .filter(|&index| self.matches(&self.thumbs[index]))
            .collect()
    }

    fn shown_ids(&self) -> Vec<WindowId> {
        self.shown()
            .into_iter()
            .map(|i| self.thumbs[i].id)
            .collect()
    }

    /// Every workspace up to the highest one in use (or active), then a
    /// "New desktop" card for the next one, as in Task View.
    fn tile_workspaces(&self) -> Vec<u8> {
        let highest = (0..WORKSPACES)
            .rev()
            .find(|&ws| self.occupancy & (1 << ws) != 0 || ws == self.active)
            .unwrap_or(0);
        (0..=(highest + 1).min(WORKSPACES - 1)).collect()
    }

    /// Whether workspace `ws` is the trailing "New desktop" card.
    fn is_new(&self, ws: u8) -> bool {
        ws != self.active
            && self.occupancy & (1 << ws) == 0
            && (ws + 1..WORKSPACES).all(|w| self.occupancy & (1 << w) == 0 && w != self.active)
            && self.tile_workspaces().last() == Some(&ws)
    }

    fn layout(&self) -> &Layout {
        &self.layout
    }

    fn compute_layout(&self) -> Layout {
        let (out_w, out_h) = self.output;
        let workspaces = self.tile_workspaces();
        let tile_height = (out_h / 8).clamp(TILE_MIN_HEIGHT, TILE_MAX_HEIGHT);
        let tile_width =
            ((u64::from(tile_height) * u64::from(out_w)) / u64::from(out_h.max(1))).max(1) as u32;
        let band_height = BAND_PAD * 2 + TILE_LABEL as u32 + tile_height;
        let band = Rect {
            x: 0,
            y: out_h as i32 - band_height as i32,
            width: out_w,
            height: band_height,
        };
        let count = workspaces.len() as u32;
        let strip = count * tile_width + count.saturating_sub(1) * TILE_GAP;
        let mut x = (out_w as i32 - strip as i32) / 2;
        let tile_y = band.y + (BAND_PAD as i32) + TILE_LABEL;
        let tiles = workspaces
            .into_iter()
            .map(|ws| {
                let rect = Rect {
                    x,
                    y: tile_y,
                    width: tile_width,
                    height: tile_height,
                };
                x += (tile_width + TILE_GAP) as i32;
                (ws, rect)
            })
            .collect();
        let search = (!self.query.is_empty()).then(|| Rect {
            x: (out_w as i32 - SEARCH_WIDTH as i32) / 2,
            y: SEARCH_TOP,
            width: SEARCH_WIDTH,
            height: SEARCH_HEIGHT,
        });
        let grid_top = search.map_or(MARGIN, |r| r.y + r.height as i32 + 28);
        let grid = Rect {
            x: MARGIN,
            y: grid_top,
            width: out_w.saturating_sub(2 * MARGIN as u32).max(1),
            height: (band.y - 28 - grid_top).max(1) as u32,
        };
        let shown = self.shown();
        let (cards, columns) = Self::grid(&shown, &self.thumbs, grid);
        Layout {
            tiles,
            band,
            search,
            grid,
            cards,
            columns,
        }
    }

    /// Lays `shown` out in the column count that gives the biggest cards.
    fn grid(shown: &[usize], thumbs: &[Thumb], area: Rect) -> (Vec<(usize, Rect)>, usize) {
        let count = shown.len() as u32;
        if count == 0 {
            return (Vec::new(), 1);
        }
        let aspect = 16.0 / 10.0;
        let mut best = (1, (1, 1));
        for columns in 1..=count {
            let rows = count.div_ceil(columns);
            let cell_w = area.width.saturating_sub((columns - 1) * GRID_GAP) / columns;
            let cell_h = (area.height.saturating_sub((rows - 1) * GRID_GAP) / rows)
                .saturating_sub(LABEL as u32);
            let size = fit(aspect, cell_w.min(MAX_CARD_WIDTH), cell_h);
            if size.0 * size.1 > best.1.0 * best.1.1 {
                best = (columns, size);
            }
        }
        let (columns, cell) = best;
        let rows = count.div_ceil(columns);
        let pitch_y = cell.1 + LABEL as u32 + GRID_GAP;
        let block_h = rows * pitch_y - GRID_GAP;
        let top = area.y + (area.height as i32 - block_h as i32).max(0) / 2;
        let cards = shown
            .iter()
            .enumerate()
            .map(|(n, &index)| {
                let row = n as u32 / columns;
                let in_row = if row == rows - 1 {
                    count - row * columns
                } else {
                    columns
                };
                let row_w = in_row * cell.0 + (in_row - 1) * GRID_GAP;
                let column = n as u32 % columns;
                let cell_x = area.x
                    + (area.width as i32 - row_w as i32) / 2
                    + (column * (cell.0 + GRID_GAP)) as i32;
                let cell_y = top + (row * pitch_y) as i32 + LABEL;
                let (w, h) = fit(thumbs[index].aspect(), cell.0, cell.1);
                (
                    index,
                    Rect {
                        x: cell_x + (cell.0 as i32 - w as i32) / 2,
                        y: cell_y + (cell.1 as i32 - h as i32) / 2,
                        width: w,
                        height: h,
                    },
                )
            })
            .collect();
        (cards, columns as usize)
    }

    /// Lays out again, cuts the shown thumbnails at their card size, and
    /// drops the pixels of hidden ones.
    fn cut(&mut self) {
        self.layout = self.compute_layout();
        let layout = &self.layout;
        for (index, thumb) in self.thumbs.iter_mut().enumerate() {
            match layout.cards.iter().find(|(i, _)| *i == index) {
                Some((_, rect)) => thumb.cut((rect.width, rect.height)),
                None => thumb.cut((0, 0)),
            }
        }
    }

    /// A workspace tile's miniature: each window's frame scaled into it.
    fn miniature(&self, ws: u8, tile: Rect) -> Vec<Rect> {
        let (out_w, out_h) = self.output;
        self.thumbs
            .iter()
            .rev()
            .filter(|thumb| thumb.workspace == ws)
            .filter_map(|thumb| {
                let scale_x = f64::from(tile.width) / f64::from(out_w.max(1));
                let scale_y = f64::from(tile.height) / f64::from(out_h.max(1));
                let rect = Rect {
                    x: tile.x + (f64::from(thumb.frame.x) * scale_x).round() as i32,
                    y: tile.y + (f64::from(thumb.frame.y) * scale_y).round() as i32,
                    width: ((f64::from(thumb.frame.width) * scale_x).round() as u32).max(2),
                    height: ((f64::from(thumb.frame.height) * scale_y).round() as u32).max(2),
                };
                rect.intersect(tile)
            })
            .collect()
    }

    fn drop_target(&self, layout: &Layout) -> Option<u8> {
        let press = self.press.filter(|press| press.dragging)?;
        let (x, y) = self.pointer;
        layout
            .tiles
            .iter()
            .find(|(_, rect)| contains(*rect, x, y))
            .map(|(ws, _)| *ws)
            .filter(|&ws| {
                self.thumbs
                    .get(press.card)
                    .is_some_and(|t| t.workspace != ws)
            })
    }

    pub fn scene(&self, now: Instant) -> SwitcherScene {
        let layout = self.layout();
        let progress = self.open_progress(now);
        let band_dy = if progress < 1.0 {
            ((1.0 - progress) * layout.band.height as f32).round() as i32
        } else {
            0
        };
        let band = Rect {
            y: layout.band.y + band_dy,
            ..layout.band
        };
        let target = self.drop_target(layout);
        let workspaces = layout
            .tiles
            .iter()
            .map(|&(ws, rect)| {
                let rect = Rect {
                    y: rect.y + band_dy,
                    ..rect
                };
                let new = self.is_new(ws);
                SceneWorkspace {
                    rect,
                    active: ws == self.active,
                    target: target == Some(ws),
                    new,
                    windows: if new {
                        Vec::new()
                    } else {
                        self.miniature(ws, rect)
                    },
                }
            })
            .collect();
        let mut texts: Vec<SceneText> = layout
            .tiles
            .iter()
            .map(|&(ws, rect)| SceneText {
                x: Some(rect.x + 2),
                y: rect.y + band_dy - TILE_LABEL,
                text: if self.is_new(ws) {
                    NEW_DESKTOP.to_owned()
                } else {
                    format!("Desktop {}", ws + 1)
                },
                size: 12,
                strong: ws == self.active,
                max_width: rect.width,
            })
            .collect();
        if let Some(search) = layout.search {
            texts.push(SceneText {
                x: Some(search.x + 18),
                y: search.y + 10,
                text: format!("{}|", self.query),
                size: 14,
                strong: true,
                max_width: SEARCH_WIDTH - 36,
            });
        }
        let dragged = self.press.filter(|press| press.dragging);
        let mut cards: Vec<SceneCard> = Vec::with_capacity(layout.cards.len());
        let mut lifted = None;
        for (n, &(index, rect)) in layout.cards.iter().enumerate() {
            let animated_rect = if progress < 1.0 && dragged.is_none() {
                let thumb = &self.thumbs[index];
                if thumb.workspace == self.active && thumb.frame.width > 0 && thumb.frame.height > 0
                {
                    lerp_rect(thumb.frame, rect, progress)
                } else {
                    settle_rect(rect, 0.92 + 0.08 * progress, 0)
                }
            } else {
                rect
            };
            let card = self.thumbs[index].scene_card(animated_rect, false);
            let card = SceneCard {
                plate: self.selected == Some(n),
                ..card
            };
            match dragged {
                Some(press) if press.card == index => {
                    let (x, y) = self.pointer;
                    lifted = Some(SceneCard {
                        rect: Rect {
                            x: rect.x + (x - press.x).round() as i32,
                            y: rect.y + (y - press.y).round() as i32,
                            ..rect
                        },
                        ring: true,
                        plate: false,
                        ..card
                    });
                }
                _ => cards.push(card),
            }
        }
        // The dragged card is drawn last, above the desktop cards.
        cards.extend(lifted);
        if layout.cards.is_empty() {
            texts.push(SceneText {
                x: None,
                y: layout.grid.y + layout.grid.height as i32 / 2 - 8,
                text: if self.query.is_empty() {
                    NO_WINDOWS
                } else {
                    NO_MATCHES
                }
                .to_owned(),
                size: 14,
                strong: false,
                max_width: self.output.0.saturating_sub(2 * MARGIN as u32),
            });
        }
        SwitcherScene {
            cards,
            texts,
            workspaces,
            search: layout.search,
            band: Some(band),
        }
    }

    pub fn motion(&mut self, x: f64, y: f64) -> bool {
        self.pointer = (x, y);
        if let Some(press) = self.press.as_mut() {
            if !press.dragging
                && ((x - press.x).abs() >= CLICK_SLOP || (y - press.y).abs() >= CLICK_SLOP)
            {
                press.dragging = true;
            }
            return press.dragging;
        }
        let layout = self.layout();
        let hovered = layout
            .cards
            .iter()
            .position(|&(_, rect)| contains(rect, x, y));
        if hovered.is_some() && hovered != self.selected {
            self.selected = hovered;
            return true;
        }
        false
    }

    /// Left (`middle == false`) or middle button down.
    pub fn press(&mut self, x: f64, y: f64, middle: bool) -> ViewAction {
        self.settled = true;
        self.pointer = (x, y);
        let layout = self.layout();
        if let Some(&(index, _)) = layout.cards.iter().find(|&&(_, rect)| contains(rect, x, y)) {
            if middle {
                return ViewAction::CloseWindow(self.thumbs[index].id);
            }
            self.press = Some(Press {
                card: index,
                x,
                y,
                dragging: false,
            });
            return ViewAction::None;
        }
        if middle {
            return ViewAction::None;
        }
        if let Some(&(ws, _)) = layout.tiles.iter().find(|(_, rect)| contains(*rect, x, y)) {
            return ViewAction::Workspace(ws);
        }
        if layout.search.is_some_and(|r| contains(r, x, y)) || contains(layout.band, x, y) {
            return ViewAction::None;
        }
        ViewAction::Cancel
    }

    pub fn release(&mut self) -> ViewAction {
        let layout = self.layout();
        let target = self.drop_target(layout);
        let Some(press) = self.press.take() else {
            return ViewAction::None;
        };
        let Some(thumb) = self.thumbs.get(press.card) else {
            return ViewAction::None;
        };
        if !press.dragging {
            return ViewAction::Activate(thumb.id);
        }
        match target {
            Some(ws) => ViewAction::MoveWindow(thumb.id, ws),
            // Dropped elsewhere: the card goes back.
            None => ViewAction::None,
        }
    }

    /// Navigation keys (evdev codes). Typed text comes in through
    /// [`Self::type_text`].
    pub fn key(&mut self, key: u32) -> ViewAction {
        let count = self.layout.cards.len();
        let columns = self.layout.columns;
        let mut moved = |delta: isize| {
            if count == 0 {
                return;
            }
            let next = match self.selected {
                None => 0,
                Some(current) => (current as isize + delta).clamp(0, count as isize - 1) as usize,
            };
            self.selected = Some(next);
        };
        match key {
            KEY_ESC => {
                if self.query.is_empty() {
                    return ViewAction::Cancel;
                }
                self.query.clear();
                self.selected = None;
                self.cut();
            }
            KEY_BACKSPACE => {
                if self.query.pop().is_some() {
                    self.selected = (!self.query.is_empty()).then_some(0);
                    self.cut();
                }
            }
            KEY_LEFT => moved(-1),
            KEY_RIGHT | KEY_TAB => moved(1),
            KEY_UP => moved(-(columns as isize)),
            KEY_DOWN => moved(columns as isize),
            KEY_ENTER | KEY_KPENTER => {
                let index = self.selected.unwrap_or(0);
                return self
                    .layout
                    .cards
                    .get(index)
                    .map_or(ViewAction::None, |&(i, _)| {
                        ViewAction::Activate(self.thumbs[i].id)
                    });
            }
            KEY_DELETE => {
                if let Some(&(i, _)) = self.selected.and_then(|n| self.layout.cards.get(n)) {
                    return ViewAction::CloseWindow(self.thumbs[i].id);
                }
            }
            _ => {}
        }
        ViewAction::None
    }

    /// Adds typed text to the search. Returns whether it changed.
    pub fn type_text(&mut self, text: &str) -> bool {
        // A paste is cut at `MAX_QUERY` characters too.
        let room = MAX_QUERY.saturating_sub(self.query.chars().count());
        let printable: String = text
            .chars()
            .filter(|c| !c.is_control())
            .take(room)
            .collect();
        if printable.is_empty() {
            return false;
        }
        self.settled = true;
        self.query.push_str(&printable);
        self.selected = Some(0);
        self.press = None;
        self.cut();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: (u32, u32) = (1280, 800);

    struct Fixture {
        pixels: Vec<Arc<[u32]>>,
    }

    impl Fixture {
        fn new(count: usize) -> Self {
            Self {
                pixels: (0..count)
                    .map(|i| Arc::from(vec![0xff00_0000 | i as u32; 64 * 40]))
                    .collect(),
            }
        }

        fn sources(&self, workspaces: &[u8]) -> Vec<WindowSource<'_>> {
            self.pixels
                .iter()
                .zip(workspaces)
                .enumerate()
                .map(|(i, (pixels, &workspace))| WindowSource {
                    id: (i as u64 + 1, 1),
                    app_id: ["crystal.onyx", "crystal.lattice", "org.mozilla.firefox"][i % 3],
                    title: ["Terminal", "Files", "Mozilla Firefox"][i % 3],
                    pixels: HeldPixels::Whole(Arc::clone(pixels)),
                    buffer_size: (64, 40),
                    argb: false,
                    dmabuf: None,
                    workspace,
                    frame: Rect {
                        x: 100,
                        y: 100,
                        width: 640,
                        height: 400,
                    },
                })
                .collect()
        }
    }

    #[test]
    fn alt_tab_selects_the_previous_window_and_waits_before_showing() {
        let fixture = Fixture::new(3);
        let now = Instant::now();
        let mut view = AltTab::open(&fixture.sources(&[0, 0, 1]), OUTPUT, false, false, now);
        assert_eq!(view.selected(), Some((2, 1)));
        assert!(view.scene(now).is_none());
        assert_eq!(view.wake_at(now), Some(now + ALT_TAB_DELAY));
        let later = now + ALT_TAB_DELAY;
        let scene = view.scene(later).unwrap();
        assert_eq!(scene.cards.len(), 3);
        assert!(scene.cards[1].plate);
        assert_eq!(scene.texts[0].text, "Files");
        assert!(view.tick(later));
        assert!(!view.tick(later));
        assert_eq!(view.wake_at(later), None);
        // Tab wraps around; Shift+Tab goes back.
        assert_eq!(view.key(KEY_TAB, false), ViewAction::None);
        assert_eq!(view.key(KEY_TAB, false), ViewAction::None);
        assert_eq!(view.selected(), Some((1, 1)));
        assert_eq!(view.key(KEY_TAB, true), ViewAction::None);
        assert_eq!(view.selected(), Some((3, 1)));
        assert_eq!(view.release(), ViewAction::Activate((3, 1)));
        assert_eq!(view.key(KEY_ESC, false), ViewAction::Cancel);
        let backward = AltTab::open(&fixture.sources(&[0, 0, 1]), OUTPUT, true, false, now);
        assert_eq!(backward.selected(), Some((3, 1)));
    }

    #[test]
    fn thumbnails_are_cut_once_and_redrawn_only_when_the_window_draws() {
        let mut fixture = Fixture::new(2);
        let now = Instant::now() - ALT_TAB_DELAY;
        let mut view = AltTab::open(&fixture.sources(&[0, 0]), OUTPUT, false, false, now);
        assert!(view.tick(Instant::now()), "the row is revealed");
        let first = view.scene(Instant::now()).unwrap();
        assert!(!view.refresh(&fixture.sources(&[0, 0]), Instant::now()));
        let same = view.scene(Instant::now()).unwrap();
        assert!(first == same);
        assert!(Arc::ptr_eq(&first.cards[0].pixels, &same.cards[0].pixels));
        assert_eq!(
            first.cards[0].pixels.len(),
            (first.cards[0].size.0 * first.cards[0].size.1) as usize
        );
        // The second window commits a new frame: only its card changes.
        fixture.pixels[1] = Arc::from(vec![0xffff_ffff; 64 * 40]);
        assert!(view.refresh(&fixture.sources(&[0, 0]), Instant::now()));
        let live = view.scene(Instant::now()).unwrap();
        assert!(Arc::ptr_eq(&first.cards[0].pixels, &live.cards[0].pixels));
        assert!(!Arc::ptr_eq(&first.cards[1].pixels, &live.cards[1].pixels));
        assert_eq!(live.cards[1].pixels[0], 0xffff_ffff);
        // It keeps drawing: the next frame waits out `THUMB_INTERVAL`, and
        // the view wakes once to cut it.
        fixture.pixels[1] = Arc::from(vec![0xff00_ff00; 64 * 40]);
        let drawn = Instant::now();
        assert!(!view.refresh(&fixture.sources(&[0, 0]), drawn));
        let due = view.wake_at(drawn).expect("a stale thumbnail is due");
        assert!(due > drawn && due <= drawn + THUMB_INTERVAL);
        assert!(view.tick(due));
        assert_eq!(view.scene(due).unwrap().cards[1].pixels[0], 0xff00_ff00);
        assert_eq!(view.wake_at(due), None);
        // A window that closed loses its card.
        let sources = fixture.sources(&[0, 0]);
        assert!(view.refresh(&sources[..1], Instant::now()));
        assert_eq!(view.len(), 1);
    }

    #[test]
    fn a_long_row_shrinks_and_keeps_the_selection_on_screen() {
        let fixture = Fixture::new(MAX_WINDOWS);
        let now = Instant::now() - ALT_TAB_DELAY;
        let mut view = AltTab::open(
            &fixture.sources(&[0; MAX_WINDOWS]),
            OUTPUT,
            true,
            false,
            now,
        );
        let scene = view.scene(Instant::now()).unwrap();
        let ring = scene.cards.iter().find(|card| card.plate).unwrap();
        assert!(ring.rect.x >= MARGIN);
        assert!(ring.rect.x + ring.rect.width as i32 <= OUTPUT.0 as i32 - MARGIN);
        assert!(ring.rect.height < ALT_TAB_HEIGHT);
        view.step(1);
        assert_eq!(view.selected(), Some((1, 1)));
    }

    #[test]
    fn overview_shows_the_active_workspace_and_searches_every_window() {
        let fixture = Fixture::new(3);
        let now = Instant::now();
        let mut view = Overview::open(&fixture.sources(&[0, 1, 0]), 0, 0b11, OUTPUT, false, now);
        let scene = view.scene(now);
        assert_eq!(scene.cards.len(), 2);
        // Desktops 1 and 2 are in use; a third card makes a new one.
        assert_eq!(scene.workspaces.len(), 3);
        assert!(scene.workspaces[2].new);
        assert!(scene.texts.iter().any(|t| t.text == NEW_DESKTOP));
        assert!(scene.search.is_none());
        assert!(scene.workspaces[0].active);
        assert_eq!(scene.workspaces[0].windows.len(), 2);
        assert_eq!(scene.workspaces[1].windows.len(), 1);
        assert!(view.type_text("fire"));
        let scene = view.scene(now);
        assert_eq!(scene.cards.len(), 1);
        assert_eq!(scene.cards[0].name, "Firefox");
        assert!(scene.cards[0].plate);
        assert!(scene.search.is_some());
        assert_eq!(view.key(KEY_ENTER), ViewAction::Activate((3, 1)));
        // "Files" is on workspace 2, not the active one; search finds it.
        assert_eq!(view.key(KEY_ESC), ViewAction::None);
        assert!(view.type_text("files"));
        assert_eq!(view.key(KEY_ENTER), ViewAction::Activate((2, 1)));
        assert!(view.type_text("zzz"));
        assert!(view.scene(now).cards.is_empty());
        assert!(view.scene(now).texts.iter().any(|t| t.text == NO_MATCHES));
        assert_eq!(view.key(KEY_ESC), ViewAction::None);
        // A paste is cut at MAX_QUERY.
        assert!(view.type_text(&"x".repeat(200)));
        assert_eq!(view.query().chars().count(), MAX_QUERY);
        assert!(!view.type_text("y"));
        assert_eq!(view.key(KEY_ESC), ViewAction::None);
        assert_eq!(view.key(KEY_ESC), ViewAction::Cancel);
    }

    #[test]
    fn overview_drags_a_window_to_another_workspace() {
        let fixture = Fixture::new(2);
        let now = Instant::now();
        let mut view = Overview::open(&fixture.sources(&[0, 0]), 0, 0b1, OUTPUT, false, now);
        let layout = view.compute_layout();
        let (_, card) = layout.cards[0];
        let (_, tile) = layout.tiles[1];
        let start = (f64::from(card.x + 10), f64::from(card.y + 10));
        assert_eq!(view.press(start.0, start.1, false), ViewAction::None);
        let over = (
            f64::from(tile.x + tile.width as i32 / 2),
            f64::from(tile.y + tile.height as i32 / 2),
        );
        assert!(view.motion(over.0, over.1));
        let scene = view.scene(now);
        assert!(scene.workspaces[1].target);
        assert!(scene.cards.last().unwrap().ring);
        let id = view.thumbs[layout.cards[0].0].id;
        assert_eq!(view.release(), ViewAction::MoveWindow(id, 1));
        // A click (no drag) opens; a click on a tile switches; empty
        // space closes.
        assert_eq!(view.press(start.0, start.1, false), ViewAction::None);
        assert_eq!(view.release(), ViewAction::Activate(id));
        assert_eq!(view.press(over.0, over.1, false), ViewAction::Workspace(1));
        assert_eq!(view.press(2.0, 2.0, false), ViewAction::Cancel);
        assert_eq!(
            view.press(start.0, start.1, true),
            ViewAction::CloseWindow(id)
        );
    }

    #[test]
    fn overview_follows_workspace_changes_and_frees_hidden_thumbnails() {
        let fixture = Fixture::new(2);
        let now = Instant::now();
        let mut view = Overview::open(&fixture.sources(&[0, 1]), 0, 0b11, OUTPUT, false, now);
        assert!(!view.thumbs[0].pixels.is_empty());
        assert!(view.thumbs[1].pixels.is_empty());
        assert!(view.refresh(&fixture.sources(&[0, 1]), 1, 0b11, Instant::now()));
        assert!(view.thumbs[0].pixels.is_empty());
        assert!(!view.thumbs[1].pixels.is_empty());
        assert!(!view.refresh(&fixture.sources(&[0, 1]), 1, 0b11, Instant::now()));
        // A high occupied workspace adds cards up to a new one past it.
        assert!(view.refresh(&fixture.sources(&[0, 6]), 1, 0b100_0001, Instant::now()));
        assert_eq!(view.scene(now).workspaces.len(), 8);
        assert!(view.scene(now).workspaces[7].new);
        assert!(!view.scene(now).workspaces[2].new);
    }

    #[test]
    fn keyboard_moves_through_the_grid() {
        let fixture = Fixture::new(6);
        let mut view = Overview::open(
            &fixture.sources(&[0; 6]),
            0,
            0b1,
            OUTPUT,
            false,
            Instant::now(),
        );
        assert_eq!(view.key(KEY_RIGHT), ViewAction::None);
        assert_eq!(view.selected, Some(0));
        view.key(KEY_DOWN);
        let layout = view.compute_layout();
        let columns = layout.columns;
        assert!(columns > 1);
        assert_eq!(view.selected, Some(columns.min(5)));
        view.key(KEY_LEFT);
        assert_eq!(
            view.key(KEY_DELETE),
            ViewAction::CloseWindow(view.thumbs[layout.cards[columns.min(5) - 1].0].id)
        );
    }

    #[test]
    fn animations_follow_the_setting() {
        let fixture = Fixture::new(2);
        let start = Instant::now();

        // Overview with animations off: settled immediately, no wake timer.
        let mut instant = Overview::open(&fixture.sources(&[0, 0]), 0, 0b1, OUTPUT, false, start);
        assert_eq!(instant.wake_at(start), None);
        assert!(!instant.tick(start));
        let resting = instant.scene(start);

        // Overview with animations on: cards glide from window frames and the
        // bottom band slides up until OVERVIEW_OPEN elapses.
        let mut animated = Overview::open(&fixture.sources(&[0, 0]), 0, 0b1, OUTPUT, true, start);
        assert!(animated.wake_at(start).is_some());
        let first = animated.scene(start);
        assert_ne!(first.cards[0].rect, resting.cards[0].rect);
        assert!(first.band.unwrap().y > resting.band.unwrap().y);
        assert!(animated.tick(start + OVERVIEW_OPEN / 2));
        let end = start + OVERVIEW_OPEN;
        assert!(animated.tick(end));
        assert!(!animated.tick(end));
        assert_eq!(animated.wake_at(end), None);
        assert_eq!(animated.scene(end).cards[0].rect, resting.cards[0].rect);
        assert_eq!(animated.scene(end).band, resting.band);

        // Alt+Tab with animations on animates after ALT_TAB_DELAY, then stops.
        let mut tab = AltTab::open(&fixture.sources(&[0, 0]), OUTPUT, false, true, start);
        let reveal = start + ALT_TAB_DELAY;
        assert!(tab.tick(reveal));
        assert!(tab.wake_at(reveal).is_some());
        let mid = tab.scene(reveal).unwrap();
        let tab_end = reveal + ALT_TAB_REVEAL;
        assert!(tab.tick(tab_end));
        assert!(!tab.tick(tab_end));
        assert_eq!(tab.wake_at(tab_end), None);
        let settled = tab.scene(tab_end).unwrap();
        assert_ne!(mid.cards[0].rect, settled.cards[0].rect);
    }

    #[test]
    fn dmabuf_windows_skip_cpu_scaling_and_update_only_their_card() {
        use crate::desktop::{ClientBuffer, DamageHistory};
        use crystal_sys::gpu::{Dmabuf, Format, MODIFIER_LINEAR};

        let make_dmabuf = || {
            Arc::new(ClientBuffer::new(Dmabuf {
                width: 640,
                height: 400,
                format: Format::Xrgb8888,
                modifier: MODIFIER_LINEAR,
                planes: Vec::new(),
            }))
        };
        let empty: Arc<[u32]> = Arc::from(Vec::new());
        let shm: Arc<[u32]> = Arc::from(vec![0xff11_2233; 64 * 40]);
        let buf1 = make_dmabuf();
        let buf2 = make_dmabuf();
        let history = DamageHistory::default();

        let make_sources = |buf: &Arc<ClientBuffer>, hist: &DamageHistory| {
            vec![
                WindowSource {
                    id: (1, 1),
                    app_id: "crystal.onyx",
                    title: "GPU Window",
                    pixels: HeldPixels::Whole(Arc::clone(&empty)),
                    buffer_size: (640, 400),
                    argb: false,
                    dmabuf: Some(CardDmabuf {
                        id: (1, 1),
                        buffer: Arc::clone(buf),
                        buffer_size: (640, 400),
                        source_offset: (0, 0),
                        buffer_transform: crate::desktop::BufferTransform::NORMAL,
                        argb: false,
                        color: None,
                        history: hist.clone(),
                    }),
                    workspace: 0,
                    frame: Rect {
                        x: 0,
                        y: 0,
                        width: 640,
                        height: 400,
                    },
                },
                WindowSource {
                    id: (2, 1),
                    app_id: "crystal.lattice",
                    title: "SHM Window",
                    pixels: HeldPixels::Whole(Arc::clone(&shm)),
                    buffer_size: (64, 40),
                    argb: false,
                    dmabuf: None,
                    workspace: 0,
                    frame: Rect {
                        x: 640,
                        y: 0,
                        width: 640,
                        height: 400,
                    },
                },
            ]
        };

        let now = Instant::now();
        let mut view = Overview::open(&make_sources(&buf1, &history), 0, 0b1, OUTPUT, false, now);
        let first = view.scene(now);
        assert!(first.cards[0].pixels.is_empty());
        assert!(first.cards[0].dmabuf.is_some());
        assert!(!first.cards[1].pixels.is_empty());
        assert!(first.cards[1].dmabuf.is_none());
        assert!(!view.refresh(&make_sources(&buf1, &history), 0, 0b1, Instant::now()));

        // New dma-buf commit: only card 0 reports a pixel change.
        assert!(view.refresh(&make_sources(&buf2, &history), 0, 0b1, Instant::now()));
        let updated = view.scene(now);
        let changed = updated.pixel_changes(&first).unwrap();
        assert_eq!(changed, vec![updated.cards[0].rect]);
    }
}
