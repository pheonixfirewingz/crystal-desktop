//! Leaf controls first needed by the shell (`plan/ui_design_spec.md`,
//! "Taskbar", "Start menu", and `plan/tray_widgets_design_spec.md`):
//! [`Slider`], [`Badge`], [`SearchField`], [`Diagram`], [`Logo`],
//! [`Indicator`], [`Avatar`], and [`AppLogoView`].

use crate::geom::{Constraints, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::text::{FontWeight, TextAlign, TextEngine, TextStyle};
use crate::theme::{ColorToken, Theme, blend_over, with_alpha_factor};
use crate::tree::CachedText;
use crate::widgets::{Interaction, LeafDiff, Thumbnail, get_or_layout_text};
use crystal_renderer::{Canvas, CornerRadii, InnerStroke};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

fn fill_or(constraints: Constraints, fallback: f32) -> f32 {
    if constraints.max.width.is_finite() {
        constraints.max.width
    } else {
        fallback.max(constraints.min.width)
    }
}

/// Horizontal range slider (`input[type=range]` with `accent-color`): a 4px
/// track filled with `accent` up to a 16px `accent` thumb. Dragging anywhere
/// on it sends `on_change` with the new value (0–1); releasing sends
/// `on_release`.
#[derive(Clone, Debug)]
pub struct Slider<Msg> {
    pub value: f32,
    pub on_change: Option<fn(f32) -> Msg>,
    pub on_release: Option<Msg>,
    pub disabled: bool,
}

/// Thumb radius; the thumb's centre travels between the track ends inset by it.
pub const SLIDER_THUMB_RADIUS: f32 = 8.0;
const SLIDER_HEIGHT: f32 = 24.0;
const SLIDER_TRACK: f32 = 4.0;

impl<Msg> Slider<Msg> {
    pub fn new(value: f32) -> Self {
        Self {
            value: value.clamp(0.0, 1.0),
            on_change: None,
            on_release: None,
            disabled: false,
        }
    }

    pub fn on_change(mut self, on_change: fn(f32) -> Msg) -> Self {
        self.on_change = Some(on_change);
        self
    }

    pub fn on_release(mut self, msg: Msg) -> Self {
        self.on_release = Some(msg);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn interaction(&self) -> Interaction<Msg>
    where
        Msg: Clone,
    {
        if self.disabled {
            return Interaction::default();
        }
        Interaction {
            drag: self.on_change,
            drag_end: self.on_release.clone(),
            ..Interaction::default()
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if (self.value - other.value).abs() > f32::EPSILON || self.disabled != other.disabled {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        constraints.constrain(Size::new(
            fill_or(constraints, 160.0),
            SLIDER_HEIGHT * crate::text::control_scale(),
        ))
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, scale: Scale, theme: &Theme) {
        if rect.is_empty() {
            return;
        }
        let tokens = theme.tokens();
        let opacity = if self.disabled { 0.4 } else { 1.0 };
        // The thumb and track grow with the text, like the label above.
        let k = crate::text::control_scale();
        let r = SLIDER_THUMB_RADIUS * k;
        let track_h = SLIDER_TRACK * k;
        let travel = (rect.width - r * 2.0).max(0.0);
        let thumb_x = rect.x + r + travel * self.value;
        let cy = rect.y + rect.height * 0.5;
        let track = Rect::new(rect.x, cy - track_h * 0.5, rect.width, track_h);
        let radii = Radii::uniform(track_h * 0.5).to_physical(scale);
        canvas.rounded_fill_corners(
            scale.to_physical_rect(track),
            radii,
            with_alpha_factor(tokens.press, opacity),
        );
        let filled = Rect::new(track.x, track.y, (thumb_x - track.x).max(0.0), track.height);
        canvas.rounded_fill_corners(
            scale.to_physical_rect(filled),
            radii,
            with_alpha_factor(tokens.accent, opacity),
        );
        let s = scale.factor();
        canvas.circle(
            thumb_x * s,
            cy * s,
            r * s,
            with_alpha_factor(tokens.accent, opacity),
        );
    }
}

/// Unread count pill: `accent` fill, 18px high, `on accent` 10px bold
/// tabular digits (`.badge`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub count: u32,
}

impl Badge {
    pub fn new(count: u32) -> Self {
        Self { count }
    }

    fn text(&self) -> String {
        if self.count > 99 {
            "99+".into()
        } else {
            self.count.to_string()
        }
    }

    fn style() -> TextStyle {
        TextStyle::caption()
            .with_size(10.0)
            .with_weight(FontWeight::Bold)
            .with_tabular(true)
            .with_align(TextAlign::Center)
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self.text().len() != other.text().len() {
            LeafDiff::Layout
        } else if self != other {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(
        &self,
        constraints: Constraints,
        scale: Scale,
        engine: &TextEngine,
        cached: &mut Option<CachedText>,
    ) -> Size {
        let layout = get_or_layout_text(cached, &self.text(), Self::style(), None, scale, engine);
        let width = (layout.logical_size().width + 10.0).max(18.0);
        constraints.constrain(Size::new(width, 18.0))
    }

    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        theme: &Theme,
        engine: &mut TextEngine,
        cached: &mut Option<CachedText>,
    ) {
        if rect.is_empty() {
            return;
        }
        let tokens = theme.tokens();
        let rect_px = scale.to_physical_rect(rect);
        canvas.rounded_fill_corners(
            rect_px,
            Radii::uniform(rect.height * 0.5).to_physical(scale),
            tokens.accent,
        );
        let layout = get_or_layout_text(cached, &self.text(), Self::style(), None, scale, engine);
        engine.draw_layout(canvas, rect_px, layout, TextAlign::Center, tokens.on_accent);
    }
}

/// Start's search field (`.search`): 40px, 12px radius, `hover` fill with an
/// `edge` ring, a magnifier, and the query or its placeholder. While focused
/// a static caret follows the text; it never blinks, so it costs no wakeups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchField {
    pub value: String,
    pub placeholder: String,
    pub focused: bool,
}

const SEARCH_HEIGHT: f32 = 40.0;
const SEARCH_PAD: f32 = 14.0;
const SEARCH_ICON: f32 = 14.0;
const SEARCH_GAP: f32 = 10.0;

impl SearchField {
    pub fn new(value: impl Into<String>, placeholder: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            placeholder: placeholder.into(),
            focused: false,
        }
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self != other {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        constraints.constrain(Size::new(
            fill_or(constraints, 280.0),
            SEARCH_HEIGHT * crate::text::control_scale(),
        ))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "widget paint borrows disjoint canvas, theme, text, icon, and node state"
    )]
    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        theme: &Theme,
        engine: &mut TextEngine,
        icons: &mut IconCache,
        cached: &mut Option<CachedText>,
    ) {
        if rect.is_empty() {
            return;
        }
        let tokens = theme.tokens();
        let rect_px = scale.to_physical_rect(rect);
        let radii = Radii::uniform(12.0).to_physical(scale);
        canvas.rounded_fill_corners(rect_px, radii, tokens.hover);
        canvas.inner_stroke(rect_px, radii, InnerStroke::Full, tokens.edge);

        // The icon and padding grow with the text, like the field.
        let k = crate::text::control_scale();
        let (pad, icon, gap) = (SEARCH_PAD * k, SEARCH_ICON * k, SEARCH_GAP * k);
        let icon_px = scale.to_physical_u32(icon).clamp(1, 256) as u16;
        let ix = scale.to_physical_i32(rect.x + pad);
        let iy = rect_px.y + (rect_px.height as i32 - i32::from(icon_px)) / 2;
        icons.draw(
            canvas,
            ix,
            iy,
            IconName::MagnifyingGlass,
            icon_px,
            tokens.text_2,
        );

        let text_x = rect.x + pad + icon + gap;
        let text_w = (rect.right() - pad - text_x).max(0.0);
        let (content, color) = if self.value.is_empty() {
            (self.placeholder.as_str(), tokens.text_3)
        } else {
            (self.value.as_str(), tokens.text)
        };
        let body = TextStyle::body();
        let style = body
            .with_size(crate::text::scaled_text_size(body.size, theme.text_scale()))
            .with_ellipsis(self.value.is_empty());
        let layout = get_or_layout_text(cached, content, style, None, scale, engine);
        let text_rect = Rect::new(text_x, rect.y, text_w, rect.height);
        let text_px = scale.to_physical_rect(text_rect);
        // Keep the end of a long query (and the caret) in view.
        let overflow = (layout.logical_size().width - text_w).max(0.0);
        let shifted = crystal_renderer::Rect {
            x: text_px.x - scale.to_physical_i32(overflow),
            ..text_px
        };
        let saved = canvas.clip();
        if let Some(inner) = saved.intersect(crystal_renderer::Rect {
            x: text_px.x - 1,
            width: text_px.width + 3,
            ..text_px
        }) {
            canvas.set_clip(inner);
            engine.draw_layout(canvas, shifted, layout, TextAlign::Start, color);
            if self.focused {
                let typed = if self.value.is_empty() {
                    0.0
                } else {
                    layout.logical_size().width - overflow
                };
                let caret_h = 16.0 * k;
                let caret = Rect::new(
                    text_x + typed + 1.0,
                    rect.y + (rect.height - caret_h) * 0.5,
                    1.5,
                    caret_h,
                );
                canvas.blend(scale.to_physical_rect(caret), tokens.text);
            }
            canvas.set_clip(saved);
        }
    }
}

/// Which window layout a [`Diagram`] shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagramKind {
    /// Three tiles: a left column and two stacked right tiles.
    Tiling,
    /// Two overlapping windows.
    Floating,
}

/// How a [`Diagram`] is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramStyle {
    /// Line glyph (the taskbar layout button), `size` px square.
    Glyph { size: u16, color: ColorToken },
    /// The 72×42 miniature in the layout radio cards (`.mini`): window-
    /// coloured rects on a `press` ground; when selected the first rect is
    /// accent-tinted.
    Mini { selected: bool },
}

/// Layout diagram used instead of an icon for tiling and floating
/// (`plan/ui_design_spec.md`, "Icons").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagram {
    pub kind: DiagramKind,
    pub style: DiagramStyle,
}

impl Diagram {
    pub fn glyph(kind: DiagramKind, size: u16, color: ColorToken) -> Self {
        Self {
            kind,
            style: DiagramStyle::Glyph { size, color },
        }
    }

    pub fn mini(kind: DiagramKind, selected: bool) -> Self {
        Self {
            kind,
            style: DiagramStyle::Mini { selected },
        }
    }

    fn size(&self) -> Size {
        match self.style {
            DiagramStyle::Glyph { size, .. } => Size::new(f32::from(size), f32::from(size)),
            DiagramStyle::Mini { .. } => Size::new(72.0, 42.0),
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self.size() != other.size() {
            LeafDiff::Layout
        } else if self != other {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        constraints.constrain(self.size())
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, scale: Scale, theme: &Theme) {
        if rect.is_empty() {
            return;
        }
        let tokens = theme.tokens();
        let own = self.size();
        let origin_x = rect.x + (rect.width - own.width) * 0.5;
        let origin_y = rect.y + (rect.height - own.height) * 0.5;
        match self.style {
            DiagramStyle::Glyph { size, color } => {
                let x = scale.to_physical_i32(origin_x);
                let y = scale.to_physical_i32(origin_y);
                let px = scale.to_physical_u32(f32::from(size)).max(1);
                let color = theme.color(color);
                match self.kind {
                    DiagramKind::Tiling => {
                        crystal_renderer::icon::layout_tiling(canvas, x, y, px, color)
                    }
                    DiagramKind::Floating => {
                        crystal_renderer::icon::layout_floating(canvas, x, y, px, color)
                    }
                }
            }
            DiagramStyle::Mini { selected } => {
                let ground = Rect::new(origin_x, origin_y, own.width, own.height);
                canvas.rounded_fill_corners(
                    scale.to_physical_rect(ground),
                    Radii::uniform(6.0).to_physical(scale),
                    tokens.press,
                );
                let rects: &[(f32, f32, f32, f32)] = match self.kind {
                    DiagramKind::Tiling => &[
                        (4.0, 4.0, 30.0, 34.0),
                        (38.0, 4.0, 30.0, 15.0),
                        (38.0, 23.0, 30.0, 15.0),
                    ],
                    DiagramKind::Floating => &[(8.0, 6.0, 38.0, 24.0), (26.0, 13.0, 38.0, 24.0)],
                };
                let accent_win = blend_over(with_alpha_factor(tokens.accent, 0.35), tokens.window);
                for (index, &(x, y, w, h)) in rects.iter().enumerate() {
                    let r = scale.to_physical_rect(Rect::new(origin_x + x, origin_y + y, w, h));
                    let radii = CornerRadii::uniform(scale.to_physical_f32(3.0));
                    let fill = if selected && index == 0 {
                        accent_win
                    } else {
                        tokens.window
                    };
                    canvas.rounded_fill_corners(r, radii, fill);
                    canvas.rounded_border_corners(
                        r,
                        radii,
                        scale.to_physical_f32(1.0),
                        tokens.edge,
                    );
                }
            }
        }
    }
}

/// The Crystal logo in the current accent (`plan/ui_design_spec.md`, "Logo").
#[derive(Clone, Debug, PartialEq)]
pub struct Logo {
    pub size: f32,
}

impl Logo {
    pub fn new(size: f32) -> Self {
        Self { size }
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self != other {
            LeafDiff::Layout
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        constraints.constrain(Size::new(self.size, self.size))
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, scale: Scale, theme: &Theme) {
        let x = rect.x + (rect.width - self.size) * 0.5;
        let y = rect.y + (rect.height - self.size) * 0.5;
        crystal_renderer::icon::crystal_logo(
            canvas,
            scale.to_physical_i32(x),
            scale.to_physical_i32(y),
            scale.to_physical_u32(self.size).max(1),
            theme.tokens().accent,
        );
    }
}

/// A taskbar app's running indicator: a 6×3 `text 3` pill 3px above the
/// bottom edge of its rect, growing to 16×3 `accent` for the focused app,
/// or 16×3 `warn` for an app whose window wants attention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indicator {
    pub running: bool,
    pub focused: bool,
    pub attention: bool,
}

impl Indicator {
    pub fn new(running: bool, focused: bool) -> Self {
        Self {
            running,
            focused,
            attention: false,
        }
    }

    /// One of the app's windows asked for the focus and did not get it.
    pub fn with_attention(mut self, attention: bool) -> Self {
        self.attention = attention;
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self != other {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        let height = if constraints.max.height.is_finite() {
            constraints.max.height
        } else {
            constraints.min.height
        };
        constraints.constrain(Size::new(fill_or(constraints, 0.0), height))
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, scale: Scale, theme: &Theme) {
        if !self.running || rect.is_empty() {
            return;
        }
        let tokens = theme.tokens();
        let (width, color) = if self.focused {
            (16.0, tokens.accent)
        } else if self.attention {
            (16.0, tokens.warn)
        } else {
            (6.0, tokens.text_3)
        };
        let pill = Rect::new(
            rect.x + (rect.width - width) * 0.5,
            rect.bottom() - 6.0,
            width,
            3.0,
        );
        canvas.rounded_fill_corners(
            scale.to_physical_rect(pill),
            Radii::uniform(1.5).to_physical(scale),
            color,
        );
    }
}

/// An app's own logo ([`crate::appicon::AppLogo`]) centred in a `size`
/// square, box-filtered to the physical size.
#[derive(Clone, Debug, PartialEq)]
pub struct AppLogoView {
    pub logo: crate::appicon::AppLogo,
    pub size: f32,
    pub opacity: f32,
}

impl AppLogoView {
    pub fn new(logo: crate::appicon::AppLogo, size: f32) -> Self {
        Self {
            logo,
            size,
            opacity: 1.0,
        }
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if (self.size - other.size).abs() > f32::EPSILON {
            LeafDiff::Layout
        } else if self != other {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        constraints.constrain(Size::new(self.size, self.size))
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, scale: Scale) {
        let logo = &self.logo;
        if logo.width == 0 || logo.height == 0 || self.opacity <= 0.0 {
            return;
        }
        // Fit the logo's aspect inside the square.
        let fit = self.size / logo.width.max(logo.height) as f32;
        let (width, height) = (logo.width as f32 * fit, logo.height as f32 * fit);
        let target = scale.to_physical_rect(Rect::new(
            rect.x + (rect.width - width) * 0.5,
            rect.y + (rect.height - height) * 0.5,
            width,
            height,
        ));
        // The canvas fades the blit itself: no dimmed copy of the logo.
        let previous = canvas.opacity();
        let opacity = (self.opacity.clamp(0.0, 1.0) * f32::from(previous)).round() as u8;
        canvas.set_opacity(opacity);
        canvas.blit_resampled_argb(
            target.x,
            target.y,
            target.width,
            target.height,
            logo.width,
            logo.height,
            &logo.pixels,
        );
        canvas.set_opacity(previous);
    }
}

/// The user's round avatar: their profile picture clipped to a circle when
/// available, otherwise an `accent` disc with the name's initial in
/// `on accent`.
#[derive(Clone, Debug)]
pub struct Avatar {
    pub initial: String,
    pub size: f32,
    pub image: Option<Arc<Thumbnail>>,
}

impl PartialEq for Avatar {
    fn eq(&self, other: &Self) -> bool {
        let same_image = match (&self.image, &other.image) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        self.initial == other.initial && self.size == other.size && same_image
    }
}

impl Avatar {
    pub fn new(name: &str, size: f32) -> Self {
        Self {
            initial: name
                .chars()
                .find(|c| c.is_alphanumeric())
                .map_or_else(|| "?".into(), |c| c.to_uppercase().collect()),
            size,
            image: None,
        }
    }

    /// Attaches a decoded profile picture to display inside the circular
    /// avatar; falls back to the initial disc when `None`.
    pub fn with_image(mut self, image: Option<Arc<Thumbnail>>) -> Self {
        self.image = image;
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if (self.size - other.size).abs() > f32::EPSILON {
            LeafDiff::Layout
        } else if self != other {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        constraints.constrain(Size::new(self.size, self.size))
    }

    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        theme: &Theme,
        engine: &mut TextEngine,
        cached: &mut Option<CachedText>,
    ) {
        let tokens = theme.tokens();
        let disc = Rect::new(
            rect.x + (rect.width - self.size) * 0.5,
            rect.y + (rect.height - self.size) * 0.5,
            self.size,
            self.size,
        );
        let disc_px = scale.to_physical_rect(disc);
        if let Some(image) = &self.image {
            let radius = (disc_px.width.min(disc_px.height) / 2).max(1);
            canvas.blit_scaled(
                disc_px.x,
                disc_px.y,
                disc_px.width,
                disc_px.height,
                image.width(),
                image.height(),
                image.pixels(),
                true,
                radius,
                crystal_renderer::RoundCorners::All,
                None,
            );
            return;
        }
        canvas.rounded_fill_corners(
            disc_px,
            Radii::uniform(self.size * 0.5).to_physical(scale),
            tokens.accent,
        );
        let style = TextStyle::small()
            .with_weight(FontWeight::Bold)
            .with_align(TextAlign::Center);
        let layout = get_or_layout_text(cached, &self.initial, style, None, scale, engine);
        engine.draw_layout(canvas, disc_px, layout, TextAlign::Center, tokens.on_accent);
    }
}

/// Cached profile picture for the current session user.
///
/// Re-checks the resolved avatar path and its file metadata on [`Self::refresh`]
/// and only decodes the PNG when the file changed, keeping idle cost at zero.
#[derive(Debug)]
pub struct AvatarCache {
    pixels: u32,
    stamp: Option<(PathBuf, Option<SystemTime>, u64)>,
    image: Option<Arc<Thumbnail>>,
}

impl AvatarCache {
    pub const fn new(pixels: u32) -> Self {
        Self {
            pixels,
            stamp: None,
            image: None,
        }
    }

    /// Re-checks the current user's profile picture and reloads it if changed.
    /// Returns `true` when the cached image changed.
    pub fn refresh(&mut self) -> bool {
        let path = crystal_config::current_user_avatar_path();
        let next_stamp = path.as_ref().and_then(|p| {
            let meta = std::fs::metadata(p).ok()?;
            Some((p.clone(), meta.modified().ok(), meta.len()))
        });
        if next_stamp == self.stamp {
            return false;
        }
        self.stamp = next_stamp;
        self.image = path
            .as_deref()
            .and_then(|p| Thumbnail::load_square_png(p, self.pixels).ok());
        true
    }

    pub fn image(&self) -> Option<Arc<Thumbnail>> {
        self.image.clone()
    }
}
