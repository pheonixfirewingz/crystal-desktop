//! Adaptive theme token consumer (`crystal_theme_v1`) and glass region
//! declarations (`crystal_glass_v1`).
//!
//! Colors come exclusively from adaptive [`Tokens`] derived in
//! `crystal_renderer`: there is no light or dark mode and no literal color
//! palette in widgets.

use crate::geom::Scale;
use crate::tree::Tree;
use crystal_renderer::{Canvas, CornerRadii, GlassCache, GlassElevation, MAX_GLASS_REGIONS};
pub use crystal_renderer::{GlassKind, GlassRegion, Side, ThemeWire, Tokens, pick_side};
use std::cell::RefCell;

thread_local! {
    static LOCAL_BACKDROP_BLUR: RefCell<Option<GlassCache>> = const { RefCell::new(None) };
}

/// Installs (or clears) the pre-blurred ¼-scale wallpaper used by
/// [`WidgetGlass::LocalGlass`] for kiosk surfaces that paint their own
/// wallpaper.
pub fn set_local_backdrop_blur(cache: Option<GlassCache>) {
    LOCAL_BACKDROP_BLUR.with_borrow_mut(|slot| *slot = cache);
}

/// Semantic adaptive color slot resolved against [`Tokens`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorToken {
    Transparent,
    Glass,
    GlassHi,
    GlassStrong,
    Rim,
    Edge,
    Shade,
    Shadow,
    Hover,
    Press,
    WindowGlass,
    WindowRead,
    WindowPage,
    WindowPanel,
    WindowOnyx,
    Window,
    Window2,
    Field,
    Text,
    Text2,
    Text3,
    Halo,
    Accent,
    OnAccent,
    /// Preview of replacing the current accent input.
    AccentChoice(Option<u32>),
    CloseHover,
    Ok,
    Warn,
    Error,
    /// The overlay scrim with its requested opacity in 8-bit units.
    Scrim(u8),
    DisabledText,
    DisabledError,
    DisabledHint,
    /// Per-app or per-category glyph color from `plan/design.md`
    /// (`#3d8bf2` Lattice, `#f0a01c` Beryl, etc.) — treated as icon data, not
    /// surface styling. Expects `0x00RRGGBB` or `0xAARRGGBB`.
    IconData(u32),
}

impl ColorToken {
    /// Resolves this token to a premultiplied ARGB `u32` using `tokens`.
    pub fn resolve(self, tokens: &Tokens) -> u32 {
        match self {
            Self::Transparent => 0,
            Self::Glass => tokens.glass,
            Self::GlassHi => tokens.glass_hi,
            Self::GlassStrong => tokens.glass_strong,
            Self::Rim => tokens.rim,
            Self::Edge => tokens.edge,
            Self::Shade => tokens.shade,
            Self::Shadow => tokens.shadow,
            Self::Hover => tokens.hover,
            Self::Press => tokens.press,
            Self::WindowGlass => tokens.window_glass,
            Self::WindowRead => tokens.window_read,
            Self::WindowPage => tokens.window_page,
            Self::WindowPanel => tokens.window_panel,
            Self::WindowOnyx => tokens.window_onyx,
            Self::Window => tokens.window,
            Self::Window2 => tokens.window_2,
            Self::Field => tokens.field_fill(),
            Self::Text => tokens.text,
            Self::Text2 => tokens.text_2,
            Self::Text3 => tokens.text_3,
            Self::Halo => tokens.halo,
            Self::Accent => tokens.accent,
            Self::OnAccent => tokens.on_accent,
            Self::AccentChoice(rgb) => {
                Tokens::from_side(
                    tokens.side,
                    tokens.k,
                    tokens.luma,
                    rgb,
                    tokens.glass_enabled,
                )
                .accent
            }
            Self::CloseHover => tokens.close_hover,
            Self::Ok => tokens.ok,
            Self::Warn => tokens.warn,
            Self::Error => tokens.error,
            Self::Scrim(alpha) => crystal_renderer::Tokens::overlay_scrim(alpha),
            Self::DisabledText => with_alpha_factor(tokens.text, 0.4),
            Self::DisabledError => with_alpha_factor(tokens.error, 0.4),
            Self::DisabledHint => with_alpha_factor(tokens.text_3, 0.4),
            Self::IconData(rgb) => {
                let adapted = tokens.icon_color(rgb & 0xff_ffff);
                if rgb <= 0xff_ffff {
                    adapted
                } else {
                    let alpha = ((rgb >> 24) & 0xff) as f32 / 255.0;
                    with_alpha_factor(adapted, alpha)
                }
            }
        }
    }
}

/// Scales all four premultiplied ARGB channels by `factor` (`0.0..=1.0`).
pub fn with_alpha_factor(premul_argb: u32, factor: f32) -> u32 {
    let f = factor.clamp(0.0, 1.0);
    if f >= 1.0 {
        return premul_argb;
    }
    if f <= 0.0 {
        return 0;
    }
    let scale_byte = |shift: u32| -> u32 {
        let ch = (premul_argb >> shift) & 255;
        ((ch as f32 * f).round().clamp(0.0, 255.0) as u32) << shift
    };
    scale_byte(24) | scale_byte(16) | scale_byte(8) | scale_byte(0)
}

/// Declares a widget's frosted-glass role for both painting and
/// `crystal_glass_v1.set_regions`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WidgetGlass {
    #[default]
    None,
    /// Standard shell/popover glass (`panel` region + gradient tint/rim/edge/shade).
    Glass { floating: bool },
    /// In-surface frosted glass for kiosk surfaces that draw their own
    /// wallpaper (e.g. `crystal-greeter`): samples the local `GlassCache`
    /// backdrop blur (when set) and composites `glass_strong` with a floating
    /// shadow so text meets WCAG AA even over busy photo wallpapers.
    LocalGlass,
    /// Window frame / title bar (`frame` glass region).
    WindowFrame,
    /// Window sidebar (`sidebar` glass region).
    Sidebar,
    /// Bubble layout page whitespace (`page` glass region).
    Page,
    /// Bubble / card panel (`panel` glass region).
    Panel,
    /// Dense body-text reading layer (`read` glass region).
    Read,
    /// Terminal glass layer (`onyx` glass region).
    Onyx,
}

impl WidgetGlass {
    /// Maps this widget glass role to the `crystal_glass_v1` wire [`GlassKind`].
    pub const fn glass_kind(self) -> Option<GlassKind> {
        match self {
            Self::None | Self::LocalGlass => None,
            Self::Glass { .. } | Self::Panel => Some(GlassKind::Panel),
            Self::WindowFrame => Some(GlassKind::Frame),
            Self::Sidebar => Some(GlassKind::Sidebar),
            Self::Page => Some(GlassKind::Page),
            Self::Read => Some(GlassKind::Read),
            Self::Onyx => Some(GlassKind::Onyx),
        }
    }

    pub const fn is_floating(self) -> bool {
        matches!(self, Self::Glass { floating: true })
    }

    /// Paints the surface tint and edges for this glass role onto `canvas`.
    pub fn paint_surface(
        self,
        canvas: &mut Canvas<'_>,
        rect_px: crystal_renderer::Rect,
        radii_px: CornerRadii,
        tokens: &Tokens,
    ) {
        match self {
            Self::None => {}
            Self::Glass { floating } => {
                let elevation = if floating {
                    GlassElevation::Floating
                } else {
                    GlassElevation::Flush
                };
                let colors = if tokens.glass_enabled {
                    if floating {
                        // Floating glass sits above the rest of its own
                        // surface (a menu or sheet over the window's
                        // content). The compositor blurs only what is
                        // behind the surface, so clear the surface's own
                        // pixels here: the card frosts the backdrop
                        // instead of tinting the content under it.
                        canvas.rounded_erase(rect_px, radii_px);
                    }
                    tokens.glass_colors(elevation)
                } else {
                    tokens.glass_strong_colors(elevation)
                };
                canvas.glass_tint(rect_px, radii_px, colors);
            }
            Self::LocalGlass => {
                if tokens.glass_enabled {
                    let size = canvas.size();
                    LOCAL_BACKDROP_BLUR.with_borrow_mut(|slot| {
                        if let Some(cache) = slot.as_mut()
                            && cache.size() == size
                        {
                            canvas.glass_backdrop_from_cache(
                                rect_px,
                                crystal_renderer::GlassMask::Corners(radii_px),
                                cache,
                            );
                        }
                    });
                }
                canvas.glass_tint(
                    rect_px,
                    radii_px,
                    tokens.glass_strong_colors(GlassElevation::Floating),
                );
            }
            Self::WindowFrame => {
                canvas.rounded_fill_corners(rect_px, radii_px, tokens.window_glass);
                canvas.inner_stroke(
                    rect_px,
                    radii_px,
                    crystal_renderer::InnerStroke::Top,
                    tokens.rim,
                );
                canvas.inner_stroke(
                    rect_px,
                    radii_px,
                    crystal_renderer::InnerStroke::Full,
                    tokens.edge,
                );
            }
            Self::Sidebar => {
                canvas.rounded_fill_corners(rect_px, radii_px, tokens.window_glass);
            }
            Self::Page => {
                canvas.rounded_fill_corners(rect_px, radii_px, tokens.window_page);
            }
            Self::Panel => {
                canvas.rounded_fill_corners(rect_px, radii_px, tokens.window_panel);
                canvas.inner_stroke(
                    rect_px,
                    radii_px,
                    crystal_renderer::InnerStroke::Full,
                    tokens.edge,
                );
            }
            Self::Read => {
                canvas.rounded_fill_corners(rect_px, radii_px, tokens.window_read);
            }
            Self::Onyx => {
                canvas.rounded_fill_corners(rect_px, radii_px, tokens.window_onyx);
            }
        }
    }
}

/// Active adaptive theme state for a surface, combining compositor
/// `crystal_theme_v1` tokens with local accessibility preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    base_tokens: Tokens,
    effective_tokens: Tokens,
    text_scale: f32,
    bold_text: bool,
    reduce_transparency: bool,
    high_contrast: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self::from_tokens(Tokens::default())
    }
}

impl Theme {
    pub fn from_tokens(tokens: Tokens) -> Self {
        Self {
            base_tokens: tokens,
            effective_tokens: tokens,
            text_scale: 1.0,
            bold_text: false,
            reduce_transparency: false,
            high_contrast: false,
        }
    }

    /// Updates tokens from compositor `crystal_theme_v1` event. Returns `true`
    /// only when the effective visual tokens changed.
    pub fn apply_tokens(&mut self, tokens: Tokens) -> bool {
        self.base_tokens = tokens;
        self.recompute_effective()
    }

    #[cfg(test)]
    /// Decodes a `crystal_theme_v1` wire payload and updates the theme.
    /// Returns `true` only when the effective visual tokens changed.
    pub fn apply_wire(&mut self, wire: ThemeWire) -> bool {
        let Some(tokens) = wire.to_tokens() else {
            return false;
        };
        self.apply_tokens(tokens)
    }

    pub fn set_reduce_transparency(&mut self, reduce: bool) -> bool {
        if self.reduce_transparency == reduce {
            return false;
        }
        self.reduce_transparency = reduce;
        self.recompute_effective()
    }

    pub fn set_text_scale(&mut self, scale: f32) -> bool {
        let clamped = scale.clamp(0.75, 2.0);
        if (self.text_scale - clamped).abs() <= f32::EPSILON {
            return false;
        }
        self.text_scale = clamped;
        true
    }

    pub fn set_bold_text(&mut self, bold: bool) -> bool {
        if self.bold_text == bold {
            return false;
        }
        self.bold_text = bold;
        true
    }

    /// Increase contrast (Refract › Accessibility): solid surfaces with
    /// stronger secondary text and edges ([`Tokens::high_contrast`]).
    pub fn set_high_contrast(&mut self, high: bool) -> bool {
        if self.high_contrast == high {
            return false;
        }
        self.high_contrast = high;
        self.recompute_effective()
    }

    pub fn high_contrast(&self) -> bool {
        self.high_contrast
    }

    fn recompute_effective(&mut self) -> bool {
        let next = Self::effective(
            self.base_tokens,
            self.reduce_transparency,
            self.high_contrast,
        );
        let changed = !self.effective_tokens.visual_eq(&next);
        self.effective_tokens = next;
        changed
    }

    fn effective(base: Tokens, reduce_transparency: bool, high_contrast: bool) -> Tokens {
        if high_contrast {
            base.high_contrast()
        } else if reduce_transparency && base.glass_enabled {
            Tokens::from_side(base.side, base.k, base.luma, base.custom_accent, false)
        } else {
            base
        }
    }

    pub fn tokens(&self) -> &Tokens {
        &self.effective_tokens
    }

    pub fn base_tokens(&self) -> &Tokens {
        &self.base_tokens
    }

    pub fn side(&self) -> Side {
        self.effective_tokens.side
    }

    pub fn glass_enabled(&self) -> bool {
        self.effective_tokens.glass_enabled
    }

    pub fn text_scale(&self) -> f32 {
        self.text_scale
    }

    pub fn bold_text(&self) -> bool {
        self.bold_text
    }

    pub fn color(&self, token: ColorToken) -> u32 {
        token.resolve(&self.effective_tokens)
    }

    /// Returns a copy of this theme whose adaptive tokens use `side`
    /// (`Side::Bright` or `Side::Dim`), keeping accessibility and accent
    /// settings intact. Used for elements (such as desktop icons) whose
    /// contrast follows their own pixel area on the wallpaper.
    pub fn with_side(&self, side: Side) -> Self {
        if self.effective_tokens.side == side {
            return self.clone();
        }
        let luma = match side {
            Side::Bright => 0.85,
            Side::Dim => 0.15,
        };
        let tokens = Tokens::from_side(
            side,
            0.0,
            luma,
            self.effective_tokens.custom_accent,
            self.effective_tokens.glass_enabled,
        );
        Self {
            base_tokens: tokens,
            effective_tokens: Self::effective(tokens, false, self.high_contrast),
            text_scale: self.text_scale,
            bold_text: self.bold_text,
            reduce_transparency: self.reduce_transparency,
            high_contrast: self.high_contrast,
        }
    }
}

/// Extracts up to `MAX_GLASS_REGIONS` (64) client-declared glass regions from a
/// laid-out [`Tree`] for `crystal_glass_v1.set_regions`.
pub fn collect_glass_regions<Msg>(
    tree: &Tree<Msg>,
    scale: Scale,
    surface_bounds: crystal_renderer::Rect,
) -> Vec<GlassRegion> {
    let mut regions = Vec::new();
    tree.visit_preorder(|node| {
        if regions.len() >= MAX_GLASS_REGIONS {
            return;
        }
        let Some(kind) = node.surface.glass_kind() else {
            return;
        };
        if node.cached_rect.is_empty() {
            return;
        }
        let phys = scale.to_physical_rect(node.cached_rect);
        let Some(clipped) = phys.intersect(surface_bounds) else {
            return;
        };
        let radius = scale.to_physical_u32(node.surface_radius());
        regions.push(GlassRegion {
            rect: clipped,
            radius,
            kind,
        });
    });
    regions
}

/// Helper for blending `overlay` (premultiplied ARGB) over `base` (premultiplied ARGB).
#[inline]
pub fn blend_over(overlay: u32, base: u32) -> u32 {
    crystal_renderer::over(overlay, base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Radii;
    use crate::layout::PanelBox;
    use crate::tree::{Node, Tree};
    use crate::widgets::Label;

    #[test]
    fn theme_only_marks_dirty_when_visual_tokens_change() {
        let mut theme = Theme::default();
        let initial = *theme.tokens();
        assert!(!theme.apply_tokens(initial));

        let dim = Tokens::derive(0.12, None, None, true);
        assert!(theme.apply_tokens(dim));
        assert_eq!(theme.side(), Side::Dim);
        assert_eq!(theme.color(ColorToken::Text), dim.text);

        // Identical wire payload causes no change.
        let wire = ThemeWire::from_tokens(&dim);
        assert!(!theme.apply_wire(wire));

        // Reduce transparency switches glass to solid without losing side.
        assert!(theme.set_reduce_transparency(true));
        assert!(!theme.glass_enabled());
        assert_eq!(theme.side(), Side::Dim);
        assert_eq!(theme.color(ColorToken::WindowGlass), dim.window);

        // Increase contrast keeps surfaces solid, the terminal included,
        // and makes secondary text as strong as body text.
        assert!(theme.set_high_contrast(true));
        assert!(!theme.glass_enabled());
        assert_eq!(theme.color(ColorToken::Text2), dim.text);
        assert_eq!(theme.tokens().window_onyx, dim.window);
        // Reduce transparency no longer changes how it looks.
        assert!(!theme.set_reduce_transparency(false));
        assert!(!theme.glass_enabled());
        assert_eq!(
            theme.with_side(Side::Bright).tokens().text_2,
            theme.with_side(Side::Bright).tokens().text
        );
        assert!(theme.set_high_contrast(false));
        assert!(theme.glass_enabled());
        assert!(theme.set_reduce_transparency(true));

        // Local side override flips text/halo tokens without mutating the base theme.
        let bright_override = theme.with_side(Side::Bright);
        assert_eq!(bright_override.side(), Side::Bright);
        assert_ne!(
            bright_override.color(ColorToken::Text),
            theme.color(ColorToken::Text)
        );
        assert_ne!(
            bright_override.color(ColorToken::Halo),
            theme.color(ColorToken::Halo)
        );
        assert_eq!(theme.side(), Side::Dim);
    }

    #[test]
    fn collect_glass_regions_reads_widget_kinds_and_respects_protocol_cap() {
        let mut tree: Tree<()> = Tree::new();
        let root = Node::panel_box(
            PanelBox::new(Node::label(Label::new("Hi"))).with_radii(Radii::uniform(12.0)),
        )
        .with_glass(WidgetGlass::WindowFrame);
        tree.reconcile(root);
        let bounds = crystal_renderer::Rect {
            x: 0,
            y: 0,
            width: 200,
            height: 100,
        };
        crate::layout::layout_tree(
            &mut tree,
            crate::geom::Size::new(200.0, 100.0),
            Scale::ONE,
            crate::event::Breakpoint::Desktop,
            &crate::text::TextEngine::from_font(
                crystal_renderer::SoftwareFont::from_bytes(minimal_test_ttf()).unwrap(),
            ),
            &Theme::default(),
        );
        let regions = collect_glass_regions(&tree, Scale::ONE, bounds);
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].kind, GlassKind::Frame);
        assert_eq!(regions[0].radius, 12);
    }

    #[test]
    fn icon_data_token_adapts_to_side_and_preserves_alpha() {
        let bright = Theme::from_tokens(Tokens::derive(0.84, None, None, true));
        let dim = Theme::from_tokens(Tokens::derive(0.12, None, None, true));

        let beryl_bright = bright.color(ColorToken::IconData(0xf0_a01c));
        let beryl_dim = dim.color(ColorToken::IconData(0xf0_a01c));
        assert_ne!(beryl_bright, beryl_dim);
        assert_eq!(beryl_bright, bright.tokens().icon_color(0xf0_a01c));
        assert_eq!(beryl_dim, dim.tokens().icon_color(0xf0_a01c));

        let half_alpha = bright.color(ColorToken::IconData(0x80f0_a01c));
        assert_eq!(half_alpha >> 24, 0x80);
    }

    fn minimal_test_ttf() -> Vec<u8> {
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12];
        let mut out = Vec::new();
        let u16_be = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_be_bytes());
        let i16_be = |b: &mut Vec<u8>, v: i16| b.extend_from_slice(&v.to_be_bytes());
        let u32_be = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_be_bytes());
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 32);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        i16_be(&mut cmap, -31);
        i16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0);

        let mut head = vec![
            0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x5F, 0x0F, 0x3C, 0xF5, 0, 3,
        ];
        u16_be(&mut head, 1000);
        head.resize(54, 0);
        head[51] = 1;

        let mut hhea = vec![0, 1, 0, 0];
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        hhea.resize(34, 0);
        u16_be(&mut hhea, 2);

        let mut hmtx = Vec::new();
        u16_be(&mut hmtx, 500);
        i16_be(&mut hmtx, 0);
        u16_be(&mut hmtx, 300);
        i16_be(&mut hmtx, 0);

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 2);
        maxp.resize(32, 0);

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", vec![0; 4]),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", vec![0; 12]),
            (b"maxp", maxp),
        ];
        u32_be(&mut out, 0x0001_0000);
        u16_be(&mut out, tables.len() as u16);
        u16_be(&mut out, 64);
        u16_be(&mut out, 2);
        u16_be(&mut out, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            u32_be(&mut out, 0);
            u32_be(&mut out, offset as u32);
            u32_be(&mut out, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }
}
