//! Phone layout pieces the compositor owns (`plan/design.md`,
//! "Phone layout"): home bar gestures and the app switcher.
//!
//! The switcher lives here, not in the shell, because only the compositor
//! holds the apps' pixels. Each card is the app's last presented frame,
//! scaled once when the switcher opens and dropped when it closes. Nothing
//! in it redraws live: the scene changes only on input and during the 200ms
//! fly-up of a closing card.

use crate::desktop::{ClientBuffer, DamageHistory, SurfaceColor};
use crate::inner::HeldPixels;
use crate::wm::{FRAME_INTERVAL, WindowId, ease_out};
use crystal_renderer::{Rect, Theme};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shortest upward swipe on the home bar that goes home.
pub const SHORT_SWIPE: f64 = 24.0;
/// Upward swipes longer than this open the switcher.
pub const LONG_SWIPE: f64 = 140.0;
/// Sideways swipes longer than this move to the previous or next app.
pub const SIDE_SWIPE: f64 = 60.0;
/// Swiping a switcher card up this far closes its app.
pub const CARD_CLOSE_SWIPE: f64 = 80.0;
/// Travel under which a press and release count as a tap.
pub const TAP_SLOP: f64 = 6.0;
/// The most cards the switcher lists. The row scrolls, so each is
/// reachable.
pub const MAX_CARDS: usize = 64;
/// Cards this far from the selected one hold a snapshot; the rest show
/// their glyph until the row scrolls to them. Bounds the switcher's memory
/// to five scaled frames however many apps are open.
const SNAPSHOT_SPAN: usize = 2;
/// Height of the glyph-and-name label above each card, and its gap.
pub const LABEL_HEIGHT: i32 = 16;
pub const LABEL_GAP: i32 = 8;
/// The hint line below the row.
pub const HINT_GAP: i32 = 18;
pub const HINT_HEIGHT: i32 = 16;
pub const HINT: &str = "Tap a card to open it. Swipe a card up to close it.";
pub const EMPTY: &str = "No open apps";
const CARD_CLOSE_DURATION: Duration = Duration::from_millis(Theme::ANIMATION_CARD_CLOSE_MS);

/// What a finished home bar swipe does. `dy` grows upward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeGesture {
    Home,
    Switcher,
    Previous,
    Next,
}

pub fn resolve_home_swipe(dx: f64, dy: f64) -> HomeGesture {
    if dx.abs() > SIDE_SWIPE && dx.abs() > dy {
        if dx < 0.0 {
            HomeGesture::Next
        } else {
            HomeGesture::Previous
        }
    } else if dy > LONG_SWIPE {
        HomeGesture::Switcher
    } else if dy > SHORT_SWIPE {
        HomeGesture::Home
    } else {
        // A tap (or a swipe too short to mean anything).
        HomeGesture::Switcher
    }
}

/// A client dma-buf sampled directly on the GPU for a live card thumbnail.
#[derive(Clone)]
pub struct CardDmabuf {
    pub id: WindowId,
    pub buffer: Arc<ClientBuffer>,
    pub buffer_size: (u32, u32),
    pub source_offset: (u32, u32),
    pub buffer_transform: crate::desktop::BufferTransform,
    pub argb: bool,
    pub color: Option<SurfaceColor>,
    pub history: DamageHistory,
}

impl PartialEq for CardDmabuf {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && Arc::ptr_eq(&self.buffer, &other.buffer)
            && self.buffer_size == other.buffer_size
            && self.source_offset == other.source_offset
            && self.buffer_transform == other.buffer_transform
            && self.argb == other.argb
            && self.color == other.color
            && self.history == other.history
    }
}

/// One open app's pixels as the switcher needs them.
pub struct CardSource<'a> {
    pub id: WindowId,
    pub app_id: &'a str,
    pub title: &'a str,
    pub pixels: HeldPixels,
    pub buffer_size: (u32, u32),
    pub argb: bool,
    pub dmabuf: Option<CardDmabuf>,
}

/// A switcher card: the app's frame, scaled once.
#[derive(Clone)]
struct Card {
    id: WindowId,
    app_id: String,
    name: String,
    pixels: Arc<[u32]>,
    dmabuf: Option<CardDmabuf>,
    /// `pixels` holds the snapshot (it may be empty for a dma-buf).
    cut: bool,
}

/// A card as drawn this frame.
#[derive(Clone)]
pub struct SceneCard {
    pub rect: Rect,
    pub size: (u32, u32),
    pub pixels: Arc<[u32]>,
    /// Live GPU buffer for dma-buf windows (sampled directly on the GPU).
    pub dmabuf: Option<CardDmabuf>,
    pub app_id: String,
    pub name: String,
    pub ring: bool,
    /// Selected: the card and its label sit on a highlight plate.
    pub plate: bool,
}

impl PartialEq for SceneCard {
    fn eq(&self, other: &Self) -> bool {
        self.rect == other.rect
            && self.ring == other.ring
            && self.plate == other.plate
            && Arc::ptr_eq(&self.pixels, &other.pixels)
            && self.dmabuf == other.dmabuf
    }
}

impl SceneCard {
    /// The same card with only its pixels changed (a live thumbnail).
    pub fn same_but_pixels(&self, other: &Self) -> bool {
        self.rect == other.rect
            && self.ring == other.ring
            && self.plate == other.plate
            && self.size == other.size
            && self.name == other.name
            && self.app_id == other.app_id
    }
}

/// A line of text in a switcher scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneText {
    /// Left edge; `None` centres the text on the output.
    pub x: Option<i32>,
    /// Top of the line.
    pub y: i32,
    pub text: String,
    pub size: u16,
    /// Primary text colour (`text`) instead of `text_2`.
    pub strong: bool,
    /// Longer text is cut with an ellipsis.
    pub max_width: u32,
}

/// A workspace tile in the overview: its windows' frames in miniature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneWorkspace {
    pub rect: Rect,
    pub active: bool,
    /// A dragged window would move here.
    pub target: bool,
    /// The trailing "New desktop" card: a plus instead of a preview.
    pub new: bool,
    pub windows: Vec<Rect>,
}

/// Everything the desktop draws for a switcher (the phone app switcher,
/// desktop `Alt+Tab`, or the overview). It replaces every layer.
#[derive(Clone, PartialEq)]
pub struct SwitcherScene {
    pub cards: Vec<SceneCard>,
    pub texts: Vec<SceneText>,
    pub workspaces: Vec<SceneWorkspace>,
    /// The overview's search field, while there is a search.
    pub search: Option<Rect>,
    /// The band the overview's desktop cards sit on.
    pub band: Option<Rect>,
}

impl SwitcherScene {
    /// Card bounds that changed when only thumbnails did, or `None` when
    /// anything else changed (the whole scene redraws).
    pub fn pixel_changes(&self, other: &Self) -> Option<Vec<Rect>> {
        if self.texts != other.texts
            || self.workspaces != other.workspaces
            || self.search != other.search
            || self.band != other.band
            || self.cards.len() != other.cards.len()
            || !self
                .cards
                .iter()
                .zip(&other.cards)
                .all(|(a, b)| a.same_but_pixels(b))
        {
            return None;
        }
        Some(
            self.cards
                .iter()
                .zip(&other.cards)
                .filter(|(a, b)| !Arc::ptr_eq(&a.pixels, &b.pixels) || a.dmabuf != b.dmabuf)
                .map(|(a, _)| a.rect)
                .collect(),
        )
    }
}

/// What the compositor does after the switcher handled input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherAction {
    None,
    /// Bring this app to the front and close the switcher.
    Open(WindowId),
    /// Ask this app to close; its card is already flying away.
    Close(WindowId),
    /// Close the switcher and show the home screen.
    Home,
    /// Close the switcher and return to the app that was in front.
    Return,
}

#[derive(Clone, Copy)]
struct Press {
    x: f64,
    y: f64,
    card: Option<usize>,
    dx: f64,
    dy: f64,
}

struct Closing {
    card: Card,
    rect: Rect,
    started: Instant,
}

pub struct Switcher {
    cards: Vec<Card>,
    selected: usize,
    card_size: (u32, u32),
    /// What the snapshots are cut from (`wm::phone_area`).
    area: Rect,
    output: (u32, u32),
    press: Option<Press>,
    closing: Option<Closing>,
    /// Arrows were used: the selected card shows a focus ring.
    keyboard: bool,
    animations: bool,
    /// Opened with no apps: it shows "No open apps" instead of going home.
    started_empty: bool,
}

/// A readable name for an app id: `crystal.onyx` → `Onyx`.
pub fn app_name(app_id: &str, title: &str) -> String {
    let base = app_id.rsplit('.').next().unwrap_or("").trim();
    if base.is_empty() {
        return title.chars().take(40).collect();
    }
    let mut chars = base.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).take(40).collect())
        .unwrap_or_default()
}

impl Switcher {
    /// Opens over `output`, with cards for `apps` (most recent first) cut
    /// from frames the size of `area`.
    pub fn open(apps: &[CardSource<'_>], output: (u32, u32), area: Rect, animations: bool) -> Self {
        let card_width = (output.0 * Theme::PHONE_CARD_WIDTH_PERCENT / 100).max(1);
        let card_height = ((u64::from(area.height) * u64::from(card_width))
            / u64::from(area.width.max(1)))
        .max(1) as u32;
        let cards = apps
            .iter()
            .take(MAX_CARDS)
            .map(|app| Card {
                id: app.id,
                app_id: app.app_id.to_owned(),
                name: app_name(app.app_id, app.title),
                pixels: Arc::from(Vec::new()),
                dmabuf: app.dmabuf.clone(),
                cut: false,
            })
            .collect::<Vec<_>>();
        let mut this = Self {
            started_empty: cards.is_empty(),
            cards,
            selected: 0,
            card_size: (card_width, card_height),
            area,
            output,
            press: None,
            closing: None,
            keyboard: false,
            animations,
        };
        this.update_snapshots(apps);
        this
    }

    /// Whether a card near the selection lacks its snapshot, or one
    /// scrolled away still holds one.
    pub fn wants_snapshots(&self) -> bool {
        self.cards
            .iter()
            .enumerate()
            .any(|(index, card)| self.near(index) != card.cut)
    }

    fn near(&self, index: usize) -> bool {
        index.abs_diff(self.selected) <= SNAPSHOT_SPAN
    }

    /// Cuts snapshots for the cards near the selection from `apps` and
    /// drops those of cards scrolled away. Returns whether any changed.
    pub fn update_snapshots(&mut self, apps: &[CardSource<'_>]) -> bool {
        let mut changed = false;
        for index in 0..self.cards.len() {
            let near = self.near(index);
            let card = &mut self.cards[index];
            if near == card.cut {
                continue;
            }
            if !near {
                card.pixels = Arc::from(Vec::new());
                card.cut = false;
                changed = true;
                continue;
            }
            let Some(app) = apps.iter().find(|app| app.id == card.id) else {
                continue;
            };
            if app.dmabuf.is_none() {
                card.pixels = snapshot(app, self.area, self.card_size).into();
            }
            card.cut = true;
            changed = true;
        }
        changed
    }

    #[cfg(test)]
    pub fn card_count(&self) -> usize {
        self.cards.len()
    }

    pub fn selected(&self) -> Option<WindowId> {
        self.cards.get(self.selected).map(|card| card.id)
    }

    /// Top of the label row, so the label, card, and hint are centred.
    fn top(&self) -> i32 {
        let block = LABEL_HEIGHT + LABEL_GAP + self.card_size.1 as i32 + HINT_GAP + HINT_HEIGHT;
        (self.output.1 as i32 - block) / 2
    }

    fn card_y(&self) -> i32 {
        self.top() + LABEL_HEIGHT + LABEL_GAP
    }

    /// Card `index`'s resting rectangle, the row following a sideways drag.
    fn card_rect(&self, index: usize) -> Rect {
        let (width, height) = self.card_size;
        let pitch = (width + Theme::PHONE_CARD_GAP) as i32;
        let row_dx = self
            .press
            .filter(|press| press.dx.abs() > press.dy.abs())
            .map_or(0, |press| press.dx.round() as i32);
        Rect {
            x: (self.output.0 as i32 - width as i32) / 2
                + (index as i32 - self.selected as i32) * pitch
                + row_dx,
            y: self.card_y(),
            width,
            height,
        }
    }

    pub fn scene(&self, now: Instant) -> SwitcherScene {
        let (width, height) = self.card_size;
        let mut cards = Vec::with_capacity(self.cards.len() + 1);
        for (index, card) in self.cards.iter().enumerate() {
            let mut rect = self.card_rect(index);
            if let Some(press) = self.press
                && press.card == Some(index)
                && press.dy < 0.0
                && -press.dy > press.dx.abs()
            {
                rect.y += press.dy.round() as i32;
            }
            if rect.x >= self.output.0 as i32 || rect.x + rect.width as i32 <= 0 {
                continue;
            }
            cards.push(SceneCard {
                rect,
                size: (width, height),
                pixels: Arc::clone(&card.pixels),
                dmabuf: card.dmabuf.clone(),
                app_id: card.app_id.clone(),
                name: card.name.clone(),
                ring: self.keyboard && index == self.selected,
                plate: false,
            });
        }
        if let Some(closing) = &self.closing {
            let t = (now.saturating_duration_since(closing.started).as_secs_f32()
                / CARD_CLOSE_DURATION.as_secs_f32())
            .clamp(0.0, 1.0);
            let travel = closing.rect.y + height as i32 * 6 / 5 + LABEL_HEIGHT + LABEL_GAP;
            cards.push(SceneCard {
                rect: Rect {
                    y: closing.rect.y - (travel as f32 * ease_out(t)).round() as i32,
                    ..closing.rect
                },
                size: (width, height),
                pixels: Arc::clone(&closing.card.pixels),
                dmabuf: closing.card.dmabuf.clone(),
                app_id: closing.card.app_id.clone(),
                name: closing.card.name.clone(),
                ring: false,
                plate: false,
            });
        }
        let empty = self.cards.is_empty() && self.closing.is_none();
        let (text, size, y) = if empty {
            (EMPTY, 15, self.output.1 as i32 / 2 - 8)
        } else {
            (HINT, 12, self.card_y() + height as i32 + HINT_GAP)
        };
        SwitcherScene {
            cards,
            texts: vec![SceneText {
                x: None,
                y,
                text: text.to_owned(),
                size,
                strong: false,
                max_width: self.output.0,
            }],
            workspaces: Vec::new(),
            search: None,
            band: None,
        }
    }

    fn card_at(&self, x: f64, y: f64) -> Option<usize> {
        (0..self.cards.len()).find(|&index| {
            let rect = self.card_rect(index);
            x >= f64::from(rect.x)
                && x < f64::from(rect.x + rect.width as i32)
                && y >= f64::from(rect.y)
                && y < f64::from(rect.y + rect.height as i32)
        })
    }

    fn on_label(&self, x: f64, y: f64) -> bool {
        let top = f64::from(self.top());
        y >= top
            && y < top + f64::from(LABEL_HEIGHT + LABEL_GAP)
            && (0..self.cards.len()).any(|index| {
                let rect = self.card_rect(index);
                x >= f64::from(rect.x) && x < f64::from(rect.x + rect.width as i32)
            })
    }

    pub fn press(&mut self, x: f64, y: f64) -> SwitcherAction {
        let card = self.card_at(x, y);
        if card.is_none() && !self.on_label(x, y) {
            // Tapping empty space goes home.
            return SwitcherAction::Home;
        }
        self.press = Some(Press {
            x,
            y,
            card,
            dx: 0.0,
            dy: 0.0,
        });
        SwitcherAction::None
    }

    /// Follows the finger. Returns whether the scene changed.
    pub fn motion(&mut self, x: f64, y: f64) -> bool {
        let Some(press) = self.press.as_mut() else {
            return false;
        };
        let (dx, dy) = (x - press.x, y - press.y);
        let changed = (dx - press.dx).abs() >= 1.0 || (dy - press.dy).abs() >= 1.0;
        press.dx = dx;
        press.dy = dy;
        changed && press.card.is_some()
    }

    /// Cancels an in-progress card press (e.g. `wl_touch.cancel`), snapping
    /// cards back without opening or closing anything.
    pub fn cancel_press(&mut self) {
        self.press = None;
    }

    pub fn release(&mut self, now: Instant) -> SwitcherAction {
        let Some(press) = self.press.take() else {
            return SwitcherAction::None;
        };
        let Some(index) = press.card else {
            return SwitcherAction::None;
        };
        if press.dy < -CARD_CLOSE_SWIPE && -press.dy > press.dx.abs() {
            let mut rect = self.card_rect(index);
            rect.y += press.dy.round() as i32;
            return self.close_card(index, rect, now);
        }
        if press.dx.abs() < TAP_SLOP && press.dy.abs() < TAP_SLOP {
            return SwitcherAction::Open(self.cards[index].id);
        }
        if press.dx.abs() > press.dy.abs()
            && press.dx.abs() > f64::from(self.card_size.0) / 4.0
            && !self.cards.is_empty()
        {
            self.selected = if press.dx < 0.0 {
                (self.selected + 1).min(self.cards.len() - 1)
            } else {
                self.selected.saturating_sub(1)
            };
        }
        SwitcherAction::None
    }

    /// Removes card `index`; it flies up from `rect`.
    fn close_card(&mut self, index: usize, rect: Rect, now: Instant) -> SwitcherAction {
        let card = self.cards.remove(index);
        let id = card.id;
        if self.selected >= self.cards.len() {
            self.selected = self.cards.len().saturating_sub(1);
        }
        self.closing = self.animations.then_some(Closing {
            card,
            rect,
            started: now,
        });
        SwitcherAction::Close(id)
    }

    /// Arrows, Enter, Delete, and Escape (evdev codes).
    pub fn key(&mut self, key: u32, now: Instant) -> SwitcherAction {
        const KEY_ESC: u32 = 1;
        const KEY_BACKSPACE: u32 = 14;
        const KEY_ENTER: u32 = 28;
        const KEY_KPENTER: u32 = 96;
        const KEY_LEFT: u32 = 105;
        const KEY_RIGHT: u32 = 106;
        const KEY_DELETE: u32 = 111;
        match key {
            KEY_ESC => SwitcherAction::Return,
            KEY_LEFT | KEY_RIGHT if !self.cards.is_empty() => {
                self.keyboard = true;
                self.selected = if key == KEY_RIGHT {
                    (self.selected + 1).min(self.cards.len() - 1)
                } else {
                    self.selected.saturating_sub(1)
                };
                SwitcherAction::None
            }
            KEY_ENTER | KEY_KPENTER => self
                .selected()
                .map_or(SwitcherAction::Home, SwitcherAction::Open),
            KEY_DELETE | KEY_BACKSPACE if !self.cards.is_empty() => {
                self.keyboard = true;
                let rect = self.card_rect(self.selected);
                self.close_card(self.selected, rect, now)
            }
            _ => SwitcherAction::None,
        }
    }

    /// Drops a card whose window went away by itself.
    pub fn retain(&mut self, open: impl Fn(WindowId) -> bool) -> bool {
        let before = self.cards.len();
        let selected = self.selected();
        self.cards.retain(|card| open(card.id));
        if let Some(id) = selected {
            self.selected = self
                .cards
                .iter()
                .position(|card| card.id == id)
                .unwrap_or(0);
        }
        self.selected = self.selected.min(self.cards.len().saturating_sub(1));
        self.cards.len() != before
    }

    /// Moves the centred card by `delta` (`< 0` previous, `> 0` next), e.g.
    /// from wheel scrolling. Returns whether the selection changed.
    pub fn step(&mut self, delta: i32) -> bool {
        if self.cards.is_empty() || delta == 0 {
            return false;
        }
        let next = if delta > 0 {
            (self.selected + 1).min(self.cards.len() - 1)
        } else {
            self.selected.saturating_sub(1)
        };
        let changed = next != self.selected;
        self.selected = next;
        changed
    }

    /// Ends a finished fly-up. Returns whether the scene changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        match &self.closing {
            Some(closing)
                if now.saturating_duration_since(closing.started) >= CARD_CLOSE_DURATION =>
            {
                self.closing = None;
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Next animation frame while a card flies up.
    pub fn wake_at(&self, now: Instant) -> Option<Instant> {
        self.closing
            .as_ref()
            .map(|closing| (now + FRAME_INTERVAL).min(closing.started + CARD_CLOSE_DURATION))
    }

    /// Whether the last card is gone and its fly-up has finished (the
    /// switcher then goes home).
    pub fn finished(&self) -> bool {
        !self.started_empty && self.cards.is_empty() && self.closing.is_none()
    }
}

/// Scales the part of an app's buffer that fills `area` to `size`.
fn snapshot(app: &CardSource<'_>, area: Rect, size: (u32, u32)) -> Vec<u32> {
    let (buffer_width, buffer_height) = app.buffer_size;
    let width = buffer_width.min(area.width);
    let height = buffer_height.min(area.height);
    let pixels = app.pixels.whole();
    if width == 0 || height == 0 || pixels.len() != buffer_width as usize * buffer_height as usize {
        return vec![0xff00_0000; size.0 as usize * size.1 as usize];
    }
    let cropped: Vec<u32>;
    let source = if (width, height) == (buffer_width, buffer_height) {
        &pixels[..]
    } else {
        cropped = pixels
            .chunks_exact(buffer_width as usize)
            .take(height as usize)
            .flat_map(|row| &row[..width as usize])
            .copied()
            .collect();
        &cropped
    };
    crystal_renderer::scale_pixels(source, width, height, size.0, size.1, app.argb)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: (u32, u32) = (390, 844);
    const AREA: Rect = Rect {
        x: 0,
        y: 36,
        width: 390,
        height: 784,
    };

    fn sources(pixels: &[u32], count: u32) -> Vec<CardSource<'static>> {
        (0..count)
            .map(|index| CardSource {
                id: (index as u64 + 1, 1),
                app_id: "crystal.onyx",
                title: "Onyx",
                pixels: HeldPixels::Whole(pixels.into()),
                buffer_size: (390, 784),
                argb: false,
                dmabuf: None,
            })
            .collect()
    }

    #[test]
    fn home_bar_swipes_follow_the_spec_thresholds() {
        assert_eq!(resolve_home_swipe(0.0, 10.0), HomeGesture::Switcher);
        assert_eq!(resolve_home_swipe(0.0, 60.0), HomeGesture::Home);
        assert_eq!(resolve_home_swipe(10.0, 139.0), HomeGesture::Home);
        assert_eq!(resolve_home_swipe(0.0, 141.0), HomeGesture::Switcher);
        assert_eq!(resolve_home_swipe(-70.0, 10.0), HomeGesture::Next);
        assert_eq!(resolve_home_swipe(70.0, 10.0), HomeGesture::Previous);
        assert_eq!(resolve_home_swipe(50.0, 0.0), HomeGesture::Switcher);
    }

    #[test]
    fn cards_are_scaled_once_and_shared_by_every_scene() {
        let pixels = vec![0x00ff_0000; 390 * 784];
        let switcher = Switcher::open(&sources(&pixels, 2), OUTPUT, AREA, true);
        assert_eq!(switcher.card_size, (257, 516));
        let now = Instant::now();
        let first = switcher.scene(now);
        let second = switcher.scene(now);
        assert!(first == second);
        assert!(Arc::ptr_eq(&first.cards[0].pixels, &second.cards[0].pixels));
        assert_eq!(first.cards[0].pixels[0], 0xffff_0000);
        // The selected card is centred.
        assert_eq!(first.cards[0].rect.x, (390 - 257) / 2);
        assert_eq!(first.cards[0].rect.width, 257);
    }

    #[test]
    fn tap_opens_swipe_up_closes_and_empty_space_goes_home() {
        let pixels = vec![0; 390 * 784];
        let mut switcher = Switcher::open(&sources(&pixels, 2), OUTPUT, AREA, false);
        let now = Instant::now();
        let card = switcher.card_rect(0);
        let (cx, cy) = (
            f64::from(card.x + 40),
            f64::from(card.y + card.height as i32 / 2),
        );
        assert_eq!(switcher.press(cx, cy), SwitcherAction::None);
        assert_eq!(switcher.release(now), SwitcherAction::Open((1, 1)));

        assert_eq!(switcher.press(cx, cy), SwitcherAction::None);
        assert!(switcher.motion(cx, cy - 120.0));
        assert_eq!(switcher.release(now), SwitcherAction::Close((1, 1)));
        assert_eq!(switcher.card_count(), 1);
        assert_eq!(switcher.selected(), Some((2, 1)));

        assert_eq!(switcher.press(4.0, 4.0), SwitcherAction::Home);
    }

    #[test]
    fn keyboard_moves_opens_closes_and_returns() {
        let pixels = vec![0; 390 * 784];
        let mut switcher = Switcher::open(&sources(&pixels, 3), OUTPUT, AREA, true);
        let now = Instant::now();
        assert_eq!(switcher.key(106, now), SwitcherAction::None);
        assert_eq!(switcher.selected(), Some((2, 1)));
        assert!(switcher.scene(now).cards.iter().any(|card| card.ring));
        assert_eq!(switcher.key(111, now), SwitcherAction::Close((2, 1)));
        assert_eq!(switcher.wake_at(now), Some(now + FRAME_INTERVAL));
        assert!(!switcher.finished());
        assert!(switcher.tick(now + CARD_CLOSE_DURATION));
        assert_eq!(switcher.wake_at(now), None);
        assert_eq!(switcher.key(28, now), SwitcherAction::Open((3, 1)));
        assert_eq!(switcher.key(1, now), SwitcherAction::Return);
    }

    /// Every app gets a card, but only those near the selection hold a
    /// snapshot; scrolling cuts the next ones and drops the far ones.
    #[test]
    fn many_apps_are_all_reachable_with_bounded_snapshots() {
        let pixels = vec![0x00ff_0000; 390 * 784];
        let apps = sources(&pixels, 20);
        let mut switcher = Switcher::open(&apps, OUTPUT, AREA, false);
        assert_eq!(switcher.card_count(), 20);
        let held = |switcher: &Switcher| {
            switcher
                .cards
                .iter()
                .filter(|card| !card.pixels.is_empty())
                .count()
        };
        assert_eq!(held(&switcher), SNAPSHOT_SPAN + 1);
        let now = Instant::now();
        for _ in 0..19 {
            switcher.key(106, now);
            if switcher.wants_snapshots() {
                switcher.update_snapshots(&apps);
            }
            assert!(held(&switcher) <= 2 * SNAPSHOT_SPAN + 1);
        }
        assert_eq!(switcher.selected(), Some((20, 1)));
        assert!(!switcher.cards[19].pixels.is_empty());
        assert!(switcher.cards[0].pixels.is_empty());
        let scene = switcher.scene(now);
        assert!(scene.cards.iter().all(|card| !card.pixels.is_empty()));
    }
}
