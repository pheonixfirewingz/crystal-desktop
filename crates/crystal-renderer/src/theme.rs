//! Adaptive color tokens derived purely from wallpaper luminance, previous
//! side (with hysteresis), accent preference, and glass toggle.
//!
//! Matches `plan/design.md` ("Color tokens" and "Adaptive look").
//! Shared by the compositor's window decorations, the shell, and `crystal-ui`.

use crate::glass::{self, GlassColors};
use crate::rgba;

/// Luminance midpoint separating bright and dim sides.
pub const SIDE_THRESHOLD: f32 = 0.5;
/// Hysteresis half-width around [`SIDE_THRESHOLD`] (`0.45` / `0.55`).
pub const SIDE_HYSTERESIS: f32 = 0.05;

/// Fixed-point denominator used to encode `k` and `L` over `crystal_theme_v1`.
pub const THEME_SCALE: u32 = 1_000_000;
/// `crystal_theme_v1` `flags` bit: frosted glass is active (`blur > 0`).
pub const THEME_FLAG_GLASS: u32 = 1 << 0;
/// `crystal_theme_v1` `flags` bit: user configured a custom accent RGB.
pub const THEME_FLAG_CUSTOM_ACCENT: u32 = 1 << 1;

/// Which side of the adaptive look a surface sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// Clear glass and dark text (wallpaper luminance > 0.5).
    Bright,
    /// Smoked glass and light text (wallpaper luminance < 0.5).
    Dim,
}

impl Side {
    /// Wire representation for `crystal_theme_v1` (`0 = bright, 1 = dim`).
    pub const fn to_u32(self) -> u32 {
        match self {
            Self::Bright => 0,
            Self::Dim => 1,
        }
    }

    /// Decodes a `crystal_theme_v1` `side` wire integer.
    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Bright),
            1 => Some(Self::Dim),
            _ => None,
        }
    }
}

/// An accent swatch preset from `plan/design.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccentPreset {
    pub name: &'static str,
    /// `None` selects the adaptive system blue per side.
    pub rgb: Option<u32>,
}

/// The six accent presets shipped by Crystal Desktop.
pub const ACCENT_PRESETS: [AccentPreset; 6] = [
    AccentPreset {
        name: "System blue",
        rgb: None,
    },
    AccentPreset {
        name: "Violet",
        rgb: Some(0x7b_5cff),
    },
    AccentPreset {
        name: "Rose",
        rgb: Some(0xd9_407a),
    },
    AccentPreset {
        name: "Amber",
        rgb: Some(0xe0_702a),
    },
    AccentPreset {
        name: "Jade",
        rgb: Some(0x16_a072),
    },
    AccentPreset {
        name: "Graphite",
        rgb: Some(0x5b_6474),
    },
];

/// Relative sRGB-channel luminance in `[0.0, 1.0]` using Rec. 709 weights.
pub fn rgb_luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * f32::from(rgb[0]) + 0.7152 * f32::from(rgb[1]) + 0.0722 * f32::from(rgb[2])) / 255.0
}

/// Selects [`Side::Bright`] or [`Side::Dim`] from mean wallpaper luminance `luma`
/// (`0.0..=1.0`) with hysteresis (`0.45` / `0.55`) against `previous`.
pub fn pick_side(luma: f32, previous: Option<Side>) -> Side {
    let luma = luma.clamp(0.0, 1.0);
    match previous {
        None => {
            if luma >= SIDE_THRESHOLD {
                Side::Bright
            } else {
                Side::Dim
            }
        }
        Some(Side::Bright) => {
            if luma < SIDE_THRESHOLD - SIDE_HYSTERESIS {
                Side::Dim
            } else {
                Side::Bright
            }
        }
        Some(Side::Dim) => {
            if luma > SIDE_THRESHOLD + SIDE_HYSTERESIS {
                Side::Bright
            } else {
                Side::Dim
            }
        }
    }
}

/// Computes `k` in `[0.0, 1.0]`: `0` far from the middle, `1` at the middle.
pub fn middle_factor(side: Side, luma: f32) -> f32 {
    let luma = luma.clamp(0.0, 1.0);
    match side {
        Side::Bright => ((0.85 - luma) / 0.35).clamp(0.0, 1.0),
        Side::Dim => ((luma - 0.15) / 0.35).clamp(0.0, 1.0),
    }
}

/// Wire payload carried by `crystal_theme_v1.tokens` and `surface_tokens`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeWire {
    pub side: u32,
    pub k: u32,
    pub luma: u32,
    pub accent: u32,
    pub flags: u32,
}

impl ThemeWire {
    /// Encodes `tokens` into wire integers.
    pub fn from_tokens(tokens: &Tokens) -> Self {
        let mut flags = 0;
        if tokens.glass_enabled {
            flags |= THEME_FLAG_GLASS;
        }
        let accent = match tokens.custom_accent {
            Some(rgb) => {
                flags |= THEME_FLAG_CUSTOM_ACCENT;
                rgb & 0xff_ffff
            }
            None => 0,
        };
        Self {
            side: tokens.side.to_u32(),
            k: (tokens.k.clamp(0.0, 1.0) * THEME_SCALE as f32).round() as u32,
            luma: (tokens.luma.clamp(0.0, 1.0) * THEME_SCALE as f32).round() as u32,
            accent,
            flags,
        }
    }

    /// Decodes wire integers into full [`Tokens`], returning `None` on invalid
    /// `side` or out-of-range fixed-point values.
    pub fn to_tokens(self) -> Option<Tokens> {
        let side = Side::from_u32(self.side)?;
        if self.k > THEME_SCALE || self.luma > THEME_SCALE {
            return None;
        }
        let glass_enabled = (self.flags & THEME_FLAG_GLASS) != 0;
        let custom_accent =
            (self.flags & THEME_FLAG_CUSTOM_ACCENT != 0).then_some(self.accent & 0xff_ffff);
        Some(Tokens::from_side(
            side,
            self.k as f32 / THEME_SCALE as f32,
            self.luma as f32 / THEME_SCALE as f32,
            custom_accent,
            glass_enabled,
        ))
    }
}

/// Full adaptive color token set (`premultiplied ARGB` `u32` values).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub side: Side,
    pub k: f32,
    pub luma: f32,
    pub backdrop_luma: f32,
    pub glass_enabled: bool,
    pub custom_accent: Option<u32>,
    pub glass: u32,
    pub glass_hi: u32,
    pub glass_strong: u32,
    pub rim: u32,
    pub edge: u32,
    pub shade: u32,
    pub shadow: u32,
    pub hover: u32,
    pub press: u32,
    pub window_glass: u32,
    pub window_read: u32,
    pub window_page: u32,
    pub window_panel: u32,
    pub window_onyx: u32,
    pub window: u32,
    pub window_2: u32,
    pub text: u32,
    pub text_2: u32,
    pub text_3: u32,
    pub halo: u32,
    /// The light dimming behind the notification centre.
    pub scrim: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub close_hover: u32,
    pub ok: u32,
    pub warn: u32,
    pub error: u32,
}

impl Default for Tokens {
    fn default() -> Self {
        // Default Aurora brightness from `plan/design.md`.
        Self::derive(0.84, None, None, true)
    }
}

/// Whether a glass surface sits flush with its container or floats with a drop shadow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlassElevation {
    /// No outer drop shadow.
    Flush,
    /// Casts the adaptive drop shadow around the surface.
    Floating,
}

impl Tokens {
    /// Neutral black scrim used by modal overlays.
    pub fn overlay_scrim(alpha: u8) -> u32 {
        rgba_f([0, 0, 0], f32::from(alpha) / 255.0)
    }

    /// Derives the complete token palette from measured wallpaper luminance
    /// `luma` (`0.0..=1.0`), `previous_side` (for `0.45`/`0.55` hysteresis),
    /// optional custom accent `0xRRGGBB`, and whether frosted glass is active.
    pub fn derive(
        luma: f32,
        previous_side: Option<Side>,
        accent: Option<u32>,
        glass_enabled: bool,
    ) -> Self {
        let luma = luma.clamp(0.0, 1.0);
        let side = pick_side(luma, previous_side);
        let k = middle_factor(side, luma);
        Self::from_side(side, k, luma, accent, glass_enabled)
    }

    /// Derives the complete token palette from an already-selected `side`, `k`,
    /// `luma`, optional custom accent `0xRRGGBB`, and `glass_enabled`.
    pub fn from_side(
        side: Side,
        k: f32,
        luma: f32,
        accent: Option<u32>,
        glass_enabled: bool,
    ) -> Self {
        let k = k.clamp(0.0, 1.0);
        let luma = luma.clamp(0.0, 1.0);
        let custom_accent = accent.map(|rgb| rgb & 0xff_ffff);

        let (
            glass_rgb,
            glass_a,
            hi_rgb,
            hi_a,
            strong_rgb,
            strong_a,
            win_rgb,
            win_a,
            page_rgb,
            page_a,
            rim,
            edge,
            shade,
            shadow,
            hover,
            press,
            solid_win_rgb,
            window,
            window_2,
            text,
            text_2,
            text_3,
            halo,
            sys_accent,
            sys_on_accent,
            ok,
            warn,
            error,
        ) = match side {
            Side::Bright => (
                mix_rgb([255, 255, 255], [236, 241, 250], k),
                0.46 + 0.14 * k,
                [255, 255, 255],
                0.72,
                [248, 249, 252],
                0.86,
                mix_rgb([246, 247, 250], [234, 239, 248], k),
                0.50 + 0.14 * k,
                mix_rgb([250, 251, 253], [236, 241, 250], k),
                0.15 + 0.12 * k,
                rgba_f([255, 255, 255], 0.95),
                rgba_f([20, 30, 60], 0.11),
                rgba_f([20, 30, 60], 0.06),
                rgba_f([24, 32, 64], 0.18),
                rgba_f([20, 30, 60], 0.07),
                rgba_f([20, 30, 60], 0.12),
                [0xf6, 0xf7, 0xfa],
                0xfff6_f7fa,
                0xffec_eef3,
                0xff15_171c,
                0xff4f_5462,
                0xff67_6c75,
                rgba_f([255, 255, 255], 0.70),
                0xff0a_62e0,
                0xffff_ffff,
                0xff12_7a3e,
                0xffa8_5500,
                0xffc2_271e,
            ),
            Side::Dim => (
                mix_rgb([28, 30, 40], [50, 53, 66], k),
                0.48 + 0.14 * k,
                mix_rgb([60, 64, 80], [80, 84, 100], k),
                0.55,
                [30, 32, 42],
                0.86,
                mix_rgb([26, 27, 34], [46, 48, 58], k),
                0.52 + 0.14 * k,
                mix_rgb([22, 23, 29], [40, 42, 50], k),
                0.15 + 0.12 * k,
                rgba_f([255, 255, 255], 0.22),
                rgba_f([255, 255, 255], 0.11),
                rgba_f([0, 0, 0], 0.25),
                rgba_f([0, 0, 0], 0.45),
                rgba_f([255, 255, 255], 0.09),
                rgba_f([255, 255, 255], 0.15),
                [0x1c, 0x1d, 0x23],
                0xff1c_1d23,
                0xff25_272f,
                0xfff2_f3f6,
                0xffb4_b8c3,
                0xff8d_919c,
                rgba_f([0, 0, 0], 0.60),
                0xff4c_96ff,
                0xff06_142b,
                0xff3a_d07a,
                0xffff_ad33,
                0xffff_5c50,
            ),
        };

        let backdrop_luma = over_luma(page_rgb, page_a, over_luma(win_rgb, win_a, luma));
        let card_l = match side {
            Side::Bright => (backdrop_luma + 0.10).clamp(0.80, 0.97),
            Side::Dim => (backdrop_luma + 0.06).clamp(0.14, 0.36),
        };
        let read_l = match side {
            Side::Bright => (backdrop_luma + 0.14).clamp(0.90, 0.98),
            Side::Dim => (backdrop_luma - 0.02).clamp(0.08, 0.20),
        };

        let glass_strong = rgba_f(strong_rgb, strong_a);
        let (glass, glass_hi, window_glass, window_page, window_panel, window_read, window_onyx) =
            if glass_enabled {
                (
                    rgba_f(glass_rgb, glass_a),
                    rgba_f(hi_rgb, hi_a),
                    rgba_f(win_rgb, win_a),
                    rgba_f(page_rgb, page_a),
                    rgba_f(cool_grey(card_l), 0.86),
                    rgba_f(cool_grey(read_l), 0.92),
                    rgba_f(solid_win_rgb, 0.72),
                )
            } else {
                (
                    glass_strong,
                    glass_strong,
                    window,
                    window,
                    window_2,
                    window,
                    window,
                )
            };

        let (accent, on_accent) = match custom_accent {
            Some(rgb) => {
                let color = 0xff00_0000 | rgb;
                (color, on_accent_for(color))
            }
            None => (sys_accent, sys_on_accent),
        };

        Self {
            side,
            k,
            luma,
            backdrop_luma,
            glass_enabled,
            custom_accent,
            glass,
            glass_hi,
            glass_strong,
            rim,
            edge,
            shade,
            shadow,
            hover,
            press,
            window_glass,
            window_read,
            window_page,
            window_panel,
            window_onyx,
            window,
            window_2,
            text,
            text_2,
            text_3,
            halo,
            scrim: rgba_f([0, 0, 0], 0.18),
            accent,
            on_accent,
            close_hover: 0xffc4_2b1c,
            ok,
            warn,
            error,
        }
    }

    /// The Increase contrast palette (Refract › Accessibility): every
    /// surface solid, secondary text as strong as body text, hints as strong
    /// as secondary text was, and edges that reach 3:1 against the window
    /// (WCAG 1.4.11).
    #[must_use]
    pub fn high_contrast(&self) -> Self {
        let mut tokens = Self::from_side(self.side, self.k, self.luma, self.custom_accent, false);
        tokens.text_3 = tokens.text_2;
        tokens.text_2 = tokens.text;
        tokens.edge = match self.side {
            Side::Bright => rgba_f([20, 30, 60], 0.55),
            Side::Dim => rgba_f([255, 255, 255], 0.45),
        };
        tokens
    }

    /// Color parameters for [`crate::Canvas::glass_tint`].
    #[must_use]
    pub fn glass_colors(&self, elevation: GlassElevation) -> GlassColors {
        GlassColors {
            glass_hi: self.glass_hi,
            glass: self.glass,
            rim: self.rim,
            edge: self.edge,
            shade: self.shade,
            shadow: matches!(elevation, GlassElevation::Floating).then_some(self.shadow),
        }
    }

    /// Translucent inset fill for text input fields (`FieldBox`). Blends with
    /// frosted glass and reading layers while keeping text legible; falls back
    /// to solid `window_2` when glass is disabled (Reduce transparency /
    /// Increase contrast).
    #[must_use]
    pub fn field_fill(&self) -> u32 {
        if self.glass_enabled {
            match self.side {
                Side::Bright => rgba_f([255, 255, 255], 0.55),
                Side::Dim => rgba_f([14, 15, 20], 0.46),
            }
        } else {
            self.window_2
        }
    }

    /// Solid/dense color parameters for [`crate::Canvas::glass_tint`] when
    /// blur is disabled or a denser fallback surface is requested.
    #[must_use]
    pub fn glass_strong_colors(&self, elevation: GlassElevation) -> GlassColors {
        GlassColors {
            glass_hi: self.glass_strong,
            glass: self.glass_strong,
            rim: self.rim,
            edge: self.edge,
            shade: self.shade,
            shadow: matches!(elevation, GlassElevation::Floating).then_some(self.shadow),
        }
    }

    /// Compares all rendered color tokens, side, and glass toggle, ignoring tiny
    /// continuous `k` / `luma` differences that quantize to identical ARGB bytes.
    pub fn visual_eq(&self, other: &Self) -> bool {
        self.side == other.side
            && self.glass_enabled == other.glass_enabled
            && self.glass == other.glass
            && self.glass_hi == other.glass_hi
            && self.glass_strong == other.glass_strong
            && self.rim == other.rim
            && self.edge == other.edge
            && self.shade == other.shade
            && self.shadow == other.shadow
            && self.hover == other.hover
            && self.press == other.press
            && self.window_glass == other.window_glass
            && self.window_read == other.window_read
            && self.window_page == other.window_page
            && self.window_panel == other.window_panel
            && self.window_onyx == other.window_onyx
            && self.window == other.window
            && self.window_2 == other.window_2
            && self.text == other.text
            && self.text_2 == other.text_2
            && self.text_3 == other.text_3
            && self.halo == other.halo
            && self.scrim == other.scrim
            && self.accent == other.accent
            && self.on_accent == other.on_accent
            && self.close_hover == other.close_hover
            && self.ok == other.ok
            && self.warn == other.warn
            && self.error == other.error
    }

    /// Adapts an icon's base `0xRRGGBB` color to the active [`Side`] so it
    /// keeps strong contrast on both clear bright glass and smoked dim glass
    /// while preserving hue.
    #[must_use]
    pub fn icon_color(&self, rgb: u32) -> u32 {
        let [r, g, b] = unpack_rgb(rgb);
        let (mut rl, mut gl, mut bl) = (srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b));
        let lum = 0.2126 * rl + 0.7152 * gl + 0.0722 * bl;
        match self.side {
            Side::Bright if lum > MAX_BRIGHT_ICON_LUMA => {
                let scale = MAX_BRIGHT_ICON_LUMA / lum;
                rl *= scale;
                gl *= scale;
                bl *= scale;
            }
            Side::Dim if lum < MIN_DIM_ICON_LUMA => {
                let t = (MIN_DIM_ICON_LUMA - lum) / (1.0 - lum);
                rl += (1.0 - rl) * t;
                gl += (1.0 - gl) * t;
                bl += (1.0 - bl) * t;
            }
            _ => {}
        }
        let adapted = [linear_to_srgb(rl), linear_to_srgb(gl), linear_to_srgb(bl)];
        0xff00_0000 | pack_rgb(adapted)
    }

    /// 16-entry ANSI terminal palette derived from the adaptive tokens
    /// (`plan/apps.md`, "Typography & Colors").
    pub fn ansi_palette(&self) -> [u32; 16] {
        let (black, magenta, cyan, white) = match self.side {
            Side::Bright => (self.text, 0xff8b_3fd9, 0xff0e_8596, self.text_2),
            Side::Dim => (self.window_2, 0xffc5_8bff, 0xff4a_d6e6, self.text),
        };
        let red = self.error;
        let green = self.ok;
        let yellow = self.warn;
        let blue = self.accent;
        let bright = |base: u32| shift_toward_text(base, self.text, 0.18);
        [
            opaque_rgb(black),
            opaque_rgb(red),
            opaque_rgb(green),
            opaque_rgb(yellow),
            opaque_rgb(blue),
            magenta,
            cyan,
            opaque_rgb(white),
            opaque_rgb(self.text_3),
            bright(red),
            bright(green),
            bright(yellow),
            bright(blue),
            bright(magenta),
            bright(cyan),
            opaque_rgb(self.text),
        ]
    }
}

/// Maximum WCAG relative luminance for an icon color on [`Side::Bright`].
/// Keeps contrast >= 5.0:1 on `window` (`#f6f7fa`), >= 4.6:1 on `window_2`
/// (`#eceef3`), and >= 3.7:1 on mid-bright glass.
const MAX_BRIGHT_ICON_LUMA: f32 = 0.145;

/// Minimum WCAG relative luminance for an icon color on [`Side::Dim`].
/// Keeps contrast >= 4.3:1 on `window` (`#1c1d23`) and >= 3.8:1 on `window_2`
/// (`#25272f`).
const MIN_DIM_ICON_LUMA: f32 = 0.22;

fn srgb_to_linear(channel: u8) -> f32 {
    let c = f32::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(linear: f32) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

fn opaque_rgb(argb: u32) -> u32 {
    0xff00_0000 | (argb & 0xff_ffff)
}

fn unpack_rgb(argb: u32) -> [u8; 3] {
    [
        ((argb >> 16) & 255) as u8,
        ((argb >> 8) & 255) as u8,
        (argb & 255) as u8,
    ]
}

/// Chooses `#000000` or `#ffffff` for text over `rgb`, whichever gives higher
/// WCAG relative-luminance contrast (guarantees `>= 4.58:1` for every RGB color).
fn on_accent_for(argb: u32) -> u32 {
    let [r, g, b] = unpack_rgb(argb);
    let lum = 0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b);
    // White vs black crossover: sqrt(1.05 * 0.05) - 0.05 ≈ 0.1791.
    if lum > 0.1791 {
        0xff00_0000
    } else {
        0xffff_ffff
    }
}

fn shift_toward_text(base: u32, text: u32, amount: f32) -> u32 {
    0xff00_0000 | pack_rgb(mix_rgb(unpack_rgb(base), unpack_rgb(text), amount))
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], k: f32) -> [u8; 3] {
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * k)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * k)
            .round()
            .clamp(0.0, 255.0) as u8,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * k)
            .round()
            .clamp(0.0, 255.0) as u8,
    ]
}

fn pack_rgb(rgb: [u8; 3]) -> u32 {
    (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2])
}

fn rgba_f(rgb: [u8; 3], alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    rgba(pack_rgb(rgb), a)
}

fn over_luma(rgb: [u8; 3], alpha: f32, under: f32) -> f32 {
    alpha * rgb_luma(rgb) + (1.0 - alpha) * under
}

fn cool_grey(v: f32) -> [u8; 3] {
    let x = (v * 255.0).round() as i32;
    [
        (x - 3).clamp(0, 255) as u8,
        x.clamp(0, 255) as u8,
        (x + 7).clamp(0, 255) as u8,
    ]
}

/// Geometry, blur, and animation constants shared by the compositor chrome,
/// the shell, and `crystal-ui`. Adaptive color tokens live in [`Tokens`].
#[derive(Clone, Copy, Debug)]
pub struct Theme;

impl Theme {
    pub const SPACING: u32 = 4;
    pub const WINDOW_RADIUS: u32 = 12;
    pub const MENU_RADIUS: u32 = 14;
    pub const POPOVER_RADIUS: u32 = 18;
    pub const TASKBAR_RADIUS: u32 = 16;
    pub const TASKBAR_HEIGHT: u32 = 48;
    pub const TASKBAR_MARGIN: u32 = 8;
    pub const TASKBAR_RESERVE: u32 = Self::TASKBAR_HEIGHT + Self::TASKBAR_MARGIN * 2;
    pub const TILING_GAP: u32 = 10;
    pub const CONTROL_RADIUS: u32 = 10;
    pub const TITLEBAR_HEIGHT: u32 = 30;
    pub const CONTROL_WIDTH: u32 = 40;
    /// Start menu width and its gap above the taskbar.
    pub const START_WIDTH: u32 = 600;
    pub const PANEL_GAP: u32 = 8;
    /// Quick Settings width.
    pub const QUICK_SETTINGS_WIDTH: u32 = 360;
    /// Phone taskbar (home-screen dock) height and radius.
    pub const PHONE_TASKBAR_HEIGHT: u32 = 56;
    pub const PHONE_TASKBAR_RADIUS: u32 = 22;
    /// Phone dock reserve: the 56px dock 8px above the bottom edge, plus
    /// the 8px gap Start keeps above it.
    pub const PHONE_TASKBAR_RESERVE: u32 = Self::PHONE_TASKBAR_HEIGHT + Self::TASKBAR_MARGIN * 2;
    /// Phone status strip at the top edge.
    pub const PHONE_STATUS_HEIGHT: u32 = 36;
    /// Phone home bar: a 134×5 pill centred in a 24px strip at the bottom.
    pub const PHONE_HOME_BAR_HEIGHT: u32 = 24;
    pub const PHONE_HOME_BAR_PILL: (u32, u32) = (134, 5);
    /// App switcher cards: 66% of the screen width, 22px radius.
    pub const PHONE_CARD_WIDTH_PERCENT: u32 = 66;
    pub const PHONE_CARD_RADIUS: u32 = 22;
    pub const PHONE_CARD_GAP: u32 = 14;
    /// Logical widths below this use the phone layout.
    pub const PHONE_MAX_WIDTH: u32 = 640;
    pub const BLUR_RADIUS: u32 = glass::DEFAULT_BLUR_RADIUS;
    pub const SATURATION: f32 = glass::DEFAULT_SATURATION;
    pub const ANIMATION_FAST_MS: u64 = 120;
    pub const ANIMATION_BASE_MS: u64 = 160;
    pub const ANIMATION_TILING_MS: u64 = 200;
    pub const ANIMATION_WORKSPACE_MS: u64 = 240;
    pub const OSD_DURATION_MS: u64 = 1100;
    /// Phone dock hide and show.
    pub const ANIMATION_DOCK_MS: u64 = 220;
    /// Switcher card closing (fly up).
    pub const ANIMATION_CARD_CLOSE_MS: u64 = 200;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_boundaries_prevent_flicker_near_middle() {
        assert_eq!(pick_side(0.50, None), Side::Bright);
        assert_eq!(pick_side(0.499, None), Side::Dim);

        // Staying on Bright until strictly below 0.45.
        assert_eq!(pick_side(0.49, Some(Side::Bright)), Side::Bright);
        assert_eq!(pick_side(0.45, Some(Side::Bright)), Side::Bright);
        assert_eq!(pick_side(0.449, Some(Side::Bright)), Side::Dim);

        // Staying on Dim until strictly above 0.55.
        assert_eq!(pick_side(0.51, Some(Side::Dim)), Side::Dim);
        assert_eq!(pick_side(0.55, Some(Side::Dim)), Side::Dim);
        assert_eq!(pick_side(0.551, Some(Side::Dim)), Side::Bright);

        // Middle factor ramps linearly between the extremes and 0.50.
        assert!((middle_factor(Side::Bright, 0.85) - 0.0).abs() < 1e-6);
        assert!((middle_factor(Side::Bright, 0.90) - 0.0).abs() < 1e-6);
        assert!((middle_factor(Side::Bright, 0.50) - 1.0).abs() < 1e-6);
        assert!((middle_factor(Side::Bright, 0.45) - 1.0).abs() < 1e-6);
        assert!((middle_factor(Side::Bright, 0.675) - 0.5).abs() < 1e-5);

        assert!((middle_factor(Side::Dim, 0.15) - 0.0).abs() < 1e-6);
        assert!((middle_factor(Side::Dim, 0.06) - 0.0).abs() < 1e-6);
        assert!((middle_factor(Side::Dim, 0.50) - 1.0).abs() < 1e-6);
        assert!((middle_factor(Side::Dim, 0.55) - 1.0).abs() < 1e-6);
        assert!((middle_factor(Side::Dim, 0.325) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn color_tokens_match_spec_tables_at_extremes() {
        // Bright extreme: L = 0.90 (Snow) => k = 0.
        let bright = Tokens::derive(0.90, None, None, true);
        assert_eq!(bright.side, Side::Bright);
        assert!((bright.k - 0.0).abs() < 1e-6);
        assert_eq!(bright.glass, rgba(0xff_ffff, 117));
        assert_eq!(bright.glass_hi, rgba(0xff_ffff, 184));
        assert_eq!(bright.glass_strong, rgba(0xf8_f9fc, 219));
        assert_eq!(bright.rim, rgba(0xff_ffff, 242));
        assert_eq!(bright.edge, rgba(0x14_1e3c, 28));
        assert_eq!(bright.shade, rgba(0x14_1e3c, 15));
        assert_eq!(bright.shadow, rgba(0x18_2040, 46));
        assert_eq!(bright.hover, rgba(0x14_1e3c, 18));
        assert_eq!(bright.press, rgba(0x14_1e3c, 31));
        assert_eq!(bright.window_glass, rgba(0xf6_f7fa, 128));
        assert_eq!(bright.window_page, rgba(0xfa_fbfd, 38));
        assert_eq!(bright.window, 0xfff6_f7fa);
        assert_eq!(bright.window_2, 0xffec_eef3);
        assert_eq!(bright.text, 0xff15_171c);
        assert_eq!(bright.text_2, 0xff4f_5462);
        assert_eq!(bright.text_3, 0xff67_6c75);
        assert_eq!(bright.accent, 0xff0a_62e0);
        assert_eq!(bright.on_accent, 0xffff_ffff);
        assert_eq!(bright.close_hover, 0xffc4_2b1c);
        assert_eq!(bright.ok, 0xff12_7a3e);
        assert_eq!(bright.warn, 0xffa8_5500);
        assert_eq!(bright.error, 0xffc2_271e);

        // Dim extreme: L = 0.12 (Midnight) => k = 0.
        let dim = Tokens::derive(0.12, None, None, true);
        assert_eq!(dim.side, Side::Dim);
        assert!((dim.k - 0.0).abs() < 1e-6);
        assert_eq!(dim.glass, rgba(0x1c_1e28, 122));
        assert_eq!(dim.glass_hi, rgba(0x3c_4050, 140));
        assert_eq!(dim.glass_strong, rgba(0x1e_202a, 219));
        assert_eq!(dim.rim, rgba(0xff_ffff, 56));
        assert_eq!(dim.edge, rgba(0xff_ffff, 28));
        assert_eq!(dim.shade, rgba(0x00_0000, 64));
        assert_eq!(dim.shadow, rgba(0x00_0000, 115));
        assert_eq!(dim.hover, rgba(0xff_ffff, 23));
        assert_eq!(dim.press, rgba(0xff_ffff, 38));
        assert_eq!(dim.window_glass, rgba(0x1a_1b22, 133));
        assert_eq!(dim.window_page, rgba(0x16_171d, 38));
        assert_eq!(dim.window, 0xff1c_1d23);
        assert_eq!(dim.window_2, 0xff25_272f);
        assert_eq!(dim.text, 0xfff2_f3f6);
        assert_eq!(dim.text_2, 0xffb4_b8c3);
        assert_eq!(dim.text_3, 0xff8d_919c);
        assert_eq!(dim.accent, 0xff4c_96ff);
        assert_eq!(dim.on_accent, 0xff06_142b);
        assert_eq!(dim.close_hover, 0xffc4_2b1c);
        assert_eq!(dim.ok, 0xff3a_d07a);
        assert_eq!(dim.warn, 0xffff_ad33);
        assert_eq!(dim.error, 0xffff_5c50);

        // Backdrop brightness and card/reading shades at extremes (k = 0).
        assert!((bright.backdrop_luma - 0.9415).abs() < 0.002);
        assert_eq!(bright.window_panel, rgba(0xf4_f7fe, 219));
        assert_eq!(bright.window_read, rgba(0xf7_faff, 235));
        assert!((dim.backdrop_luma - 0.1100).abs() < 0.002);
        assert_eq!(dim.window_panel, rgba(0x28_2b32, 219));
        assert_eq!(dim.window_read, rgba(0x14_171e, 235));

        // Tint tables at k = 1.
        let bright_mid = Tokens::derive(0.50, Some(Side::Bright), None, true);
        assert!((bright_mid.k - 1.0).abs() < 1e-6);
        assert_eq!(bright_mid.glass, rgba(0xec_f1fa, 153));
        assert_eq!(bright_mid.glass_hi, rgba(0xff_ffff, 184));
        assert_eq!(bright_mid.window_glass, rgba(0xea_eff8, 163));
        assert_eq!(bright_mid.window_page, rgba(0xec_f1fa, 69));

        let dim_mid = Tokens::derive(0.50, Some(Side::Dim), None, true);
        assert!((dim_mid.k - 1.0).abs() < 1e-6);
        assert_eq!(dim_mid.glass, rgba(0x32_3542, 158));
        assert_eq!(dim_mid.glass_hi, rgba(0x50_5464, 140));
        assert_eq!(dim_mid.window_glass, rgba(0x2e_303a, 168));
        assert_eq!(dim_mid.window_page, rgba(0x28_2a32, 69));
    }

    #[test]
    fn solid_fallback_and_custom_accent_presets_match_spec() {
        let solid_bright = Tokens::derive(0.84, None, None, false);
        assert_eq!(solid_bright.glass, solid_bright.glass_strong);
        assert_eq!(solid_bright.glass_hi, solid_bright.glass_strong);
        assert_eq!(solid_bright.window_glass, solid_bright.window);
        assert_eq!(solid_bright.window_read, solid_bright.window);
        assert_eq!(solid_bright.window_page, solid_bright.window);
        assert_eq!(solid_bright.window_panel, solid_bright.window_2);
        assert_eq!(solid_bright.window_onyx, solid_bright.window);

        let solid_dim = Tokens::derive(0.12, None, Some(0x7b_5cff), false);
        assert_eq!(solid_dim.glass, solid_dim.glass_strong);
        assert_eq!(solid_dim.window_panel, solid_dim.window_2);
        assert_eq!(solid_dim.accent, 0xff7b_5cff);
        assert_eq!(solid_dim.on_accent, 0xff00_0000);

        let black_accent = Tokens::derive(0.12, None, Some(0x00_0000), true);
        assert_eq!(black_accent.accent, 0xff00_0000);
        assert_eq!(black_accent.on_accent, 0xffff_ffff);

        let expected = [
            ("System blue", None),
            ("Violet", Some(0x7b_5cff)),
            ("Rose", Some(0xd9_407a)),
            ("Amber", Some(0xe0_702a)),
            ("Jade", Some(0x16_a072)),
            ("Graphite", Some(0x5b_6474)),
        ];
        for (preset, (name, rgb)) in ACCENT_PRESETS.iter().zip(expected) {
            assert_eq!(preset.name, name);
            assert_eq!(preset.rgb, rgb);
        }
    }

    #[test]
    fn wire_encoding_round_trips_and_rejects_invalid_values() {
        for tokens in [
            Tokens::derive(0.84, None, None, true),
            Tokens::derive(0.12, None, Some(0xd9_407a), false),
            Tokens::derive(0.48, Some(Side::Bright), Some(0x00_0000), true),
        ] {
            let wire = ThemeWire::from_tokens(&tokens);
            let decoded = wire.to_tokens().expect("valid wire encoding");
            assert!(tokens.visual_eq(&decoded));
            assert_eq!(decoded.side, tokens.side);
            assert_eq!(decoded.custom_accent, tokens.custom_accent);
            assert_eq!(decoded.glass_enabled, tokens.glass_enabled);
        }

        assert!(
            ThemeWire {
                side: 2,
                k: 0,
                luma: 0,
                accent: 0,
                flags: 0,
            }
            .to_tokens()
            .is_none()
        );
        assert!(
            ThemeWire {
                side: 0,
                k: THEME_SCALE + 1,
                luma: 0,
                accent: 0,
                flags: 0,
            }
            .to_tokens()
            .is_none()
        );
        assert!(
            ThemeWire {
                side: 0,
                k: 0,
                luma: THEME_SCALE + 1,
                accent: 0,
                flags: 0,
            }
            .to_tokens()
            .is_none()
        );
    }

    #[test]
    fn ansi_palette_adapts_to_bright_dim_and_custom_accent() {
        let bright = Tokens::derive(0.84, None, None, true);
        let dim = Tokens::derive(0.12, None, Some(0xd9_407a), true);

        let pb = bright.ansi_palette();
        let pd = dim.ansi_palette();

        for color in pb.into_iter().chain(pd) {
            assert_eq!(color >> 24, 0xff);
        }
        assert_eq!(pb[0], bright.text);
        assert_eq!(pb[1], bright.error);
        assert_eq!(pb[2], bright.ok);
        assert_eq!(pb[3], bright.warn);
        assert_eq!(pb[4], bright.accent);
        assert_eq!(pb[7], bright.text_2);
        assert_eq!(pb[8], bright.text_3);
        assert_eq!(pb[15], bright.text);

        assert_eq!(pd[0], dim.window_2);
        assert_eq!(pd[4], 0xffd9_407a);
        assert_ne!(pd[12], pd[4]);
        assert_ne!(pb[5], pd[5]);
        assert_ne!(pb[6], pd[6]);
        assert_eq!(pd[15], dim.text);
    }

    fn wcag_contrast(fg: u32, bg: u32) -> f32 {
        let lum = |argb: u32| {
            let [r, g, b] = unpack_rgb(argb);
            0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
        };
        let (l1, l2) = (lum(fg), lum(bg));
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn text_and_accent_meet_wcag_aa_on_solid_surfaces() {
        for luma in [0.84, 0.12] {
            let tokens = Tokens::derive(luma, None, None, true);
            for surface in [tokens.window, tokens.window_2] {
                for (label, color) in [
                    ("text", tokens.text),
                    ("text_2", tokens.text_2),
                    ("text_3", tokens.text_3),
                    ("accent", tokens.accent),
                ] {
                    let c = wcag_contrast(color, surface);
                    assert!(c >= 4.5, "{label} at luma {luma}: {c:.2} on #{surface:08x}");
                }
            }
        }
    }

    #[test]
    fn high_contrast_is_solid_with_strong_text_and_edges() {
        for luma in [0.84, 0.12] {
            let tokens = Tokens::derive(luma, None, None, true).high_contrast();
            assert!(!tokens.glass_enabled);
            assert_eq!(tokens.window_onyx, tokens.window);
            assert_eq!(tokens.text_2, tokens.text);
            for surface in [tokens.window, tokens.window_2] {
                assert!(wcag_contrast(tokens.text_3, surface) >= 6.0);
                let edge = crate::over(tokens.edge, surface);
                assert!(wcag_contrast(edge, surface) >= 3.0, "edge at luma {luma}");
            }
        }
    }

    #[test]
    fn status_and_icon_colors_meet_wcag_contrast_on_both_sides() {
        let bright = Tokens::derive(0.84, None, None, true);
        let dim = Tokens::derive(0.12, None, None, true);

        for (label, color) in [
            ("bright.ok", bright.ok),
            ("bright.warn", bright.warn),
            ("bright.error", bright.error),
        ] {
            let c_win = wcag_contrast(color, bright.window);
            let c_win2 = wcag_contrast(color, bright.window_2);
            assert!(
                c_win >= 4.5 && c_win2 >= 4.5,
                "{label} (#{color:08x}) contrast too low: window={c_win:.2}, window_2={c_win2:.2}"
            );
        }

        for (label, color) in [
            ("dim.ok", dim.ok),
            ("dim.warn", dim.warn),
            ("dim.error", dim.error),
        ] {
            let c_win = wcag_contrast(color, dim.window);
            let c_win2 = wcag_contrast(color, dim.window_2);
            assert!(
                c_win >= 4.5 && c_win2 >= 4.5,
                "{label} (#{color:08x}) contrast too low: window={c_win:.2}, window_2={c_win2:.2}"
            );
        }

        let app_icons = [
            0x3d_8bf2, // Lattice
            0xf0_a01c, // Beryl
            0xa8_55f7, // Opal
            0x22_a8a0, // Quartz
            0x22_a85a, // Battery / Power
            0x17_a2e6, // Wallpaper
            0xe5_483e, // Notifications
            0xd9_407a, // Sound
            0x7b_5cff, // Users
            0x1a_2433, // Arbitrary dark icon
        ];
        for rgb in app_icons {
            let on_bright = bright.icon_color(rgb);
            let on_dim = dim.icon_color(rgb);
            assert_eq!(on_bright >> 24, 0xff);
            assert_eq!(on_dim >> 24, 0xff);
            let cb = wcag_contrast(on_bright, bright.window_2);
            let cd = wcag_contrast(on_dim, dim.window);
            assert!(
                cb >= 4.5,
                "bright icon #{rgb:06x} -> #{on_bright:08x} contrast={cb:.2}"
            );
            assert!(
                cd >= 4.2,
                "dim icon #{rgb:06x} -> #{on_dim:08x} contrast={cd:.2}"
            );
        }
        // Beryl's warm amber must darken on bright glass while staying vivid on dim glass.
        assert_ne!(bright.icon_color(0xf0_a01c), dim.icon_color(0xf0_a01c));
        assert_eq!(dim.icon_color(0xf0_a01c), 0xfff0_a01c);
    }
}
