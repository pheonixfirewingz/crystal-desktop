//! Drawing toolkit for shell surfaces: an owned premultiplied-ARGB buffer
//! with text, glass panels, shadows, and app icons.

use crate::apps::{self, AppEntry};
use crystal_renderer::{Canvas, CornerRadii, InnerStroke, Rect, SoftwareFont, Tokens, icon, rgba};
use std::sync::{Mutex, OnceLock};

/// Text sizes from the design spec.
pub const CAPTION: u16 = 11;
pub const BODY: u16 = 13;
pub const TITLE: u16 = 15;

fn font() -> Option<&'static Mutex<SoftwareFont>> {
    static FONT: OnceLock<Option<Mutex<SoftwareFont>>> = OnceLock::new();
    FONT.get_or_init(|| SoftwareFont::open_default().ok().map(Mutex::new))
        .as_ref()
}

pub fn text_width(text: &str, size: u16) -> i32 {
    font()
        .and_then(|font| font.lock().ok().map(|mut font| font.measure(text, size)))
        .unwrap_or(text.chars().count() as i32 * i32::from(size) / 2)
}

/// `text` shortened with an ellipsis to fit `max_width` pixels.
pub fn ellipsize(text: &str, size: u16, max_width: i32) -> String {
    if text_width(text, size) <= max_width {
        return text.to_owned();
    }
    let mut shortened: String = text.to_owned();
    while !shortened.is_empty() {
        shortened.pop();
        let candidate = format!("{}…", shortened.trim_end());
        if text_width(&candidate, size) <= max_width {
            return candidate;
        }
    }
    String::new()
}

pub struct Painter {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl Painter {
    /// A fully transparent surface.
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
        }
    }

    pub fn canvas(&mut self) -> Canvas<'_> {
        Canvas::new(&mut self.pixels, self.width, self.height)
    }

    /// Draws `text` with its top at `y`; returns the end x.
    pub fn text(&mut self, x: i32, y: i32, text: &str, size: u16, color: u32) -> i32 {
        let Some(font) = font() else {
            return x;
        };
        let Ok(mut font) = font.lock() else {
            return x;
        };
        font.draw(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            y,
            text,
            color,
            size,
        )
    }

    pub fn text_centered(&mut self, center_x: i32, y: i32, text: &str, size: u16, color: u32) {
        let width = text_width(text, size);
        self.text(center_x - width / 2, y, text, size, color);
    }

    /// Vertical offset that centres `size` text in a row of `height`.
    pub fn baseline_in(height: u32, size: u16) -> i32 {
        (height as i32 - i32::from(size) * 5 / 4) / 2
    }

    pub fn fill(&mut self, rect: Rect, radius: u32, color: u32) {
        self.canvas().rounded_fill(rect, radius, color);
    }

    /// A soft drop shadow for a floating shape. It stays under the glass
    /// alpha threshold (`0x48` max), so it neither frosts nor takes clicks.
    pub fn shadow(&mut self, rect: Rect, radius: u32, tokens: &Tokens) {
        let alpha = (tokens.shadow >> 24).min(0x48);
        self.canvas().shadow(
            rect,
            radius,
            18,
            (0, 6),
            rgba(tokens.shadow & 0xff_ffff, alpha),
        );
    }

    /// A glass panel: vertical tint, rim, edge, and bottom shade. With `strong`
    /// the tint is denser (menus, and all glass when blur is off).
    pub fn glass(&mut self, rect: Rect, radius: u32, tokens: &Tokens, strong: bool) {
        let colors = if strong {
            tokens.glass_strong_colors(false)
        } else {
            tokens.glass_colors(false)
        };
        self.canvas()
            .glass_tint(rect, CornerRadii::uniform(radius as f32), colors);
    }

    /// The app's PNG icon, or a generated Crystal icon tile.
    pub fn app_icon(&mut self, app: Option<&AppEntry>, label: &str, x: i32, y: i32, size: u32) {
        if let Some(image) = app
            .and_then(|app| app.icon.as_deref())
            .and_then(apps::app_icon)
        {
            let scaled = crystal_renderer::scale_argb_contain(&image, size, size);
            self.canvas().blit_argb(x, y, size, size, &scaled);
            return;
        }
        let id = app.map_or(label, |app| app.id.as_str());
        let tile = Rect {
            x,
            y,
            width: size,
            height: size,
        };
        let radius = size * 9 / 40;
        let (top, bottom) = tile_colors(id);
        {
            let mut canvas = self.canvas();
            canvas.linear_gradient(tile, top, bottom, true);
        }
        // Round the gradient's corners by clearing outside the shape.
        round_corners(&mut self.pixels, self.width, tile, radius);
        let radii = CornerRadii::uniform(radius as f32);
        {
            let mut canvas = self.canvas();
            canvas.inner_stroke(tile, radii, InnerStroke::Full, rgba(0, 30));
            canvas.inner_stroke(tile, radii, InnerStroke::Top, rgba(0xff_ffff, 90));
        }
        let glyph = size * 9 / 16;
        let gx = x + ((size - glyph) / 2) as i32;
        let gy = y + ((size - glyph) / 2) as i32;
        match id {
            "crystal.onyx" => {
                let s = glyph as f32 / 16.0;
                let mut canvas = self.canvas();
                let (fx, fy) = (gx as f32, gy as f32);
                canvas.line(
                    (fx + 2.0 * s, fy + 4.0 * s),
                    (fx + 7.0 * s, fy + 8.0 * s),
                    1.8 * s,
                    0xffff_ffff,
                );
                canvas.line(
                    (fx + 7.0 * s, fy + 8.0 * s),
                    (fx + 2.0 * s, fy + 12.0 * s),
                    1.8 * s,
                    0xffff_ffff,
                );
                canvas.line(
                    (fx + 9.0 * s, fy + 12.5 * s),
                    (fx + 14.0 * s, fy + 12.5 * s),
                    1.8 * s,
                    0xffff_ffff,
                );
            }
            "crystal.lattice" => {
                let s = glyph as f32 / 16.0;
                let (fx, fy) = (gx as f32, gy as f32);
                let p = |u: f32, v: f32| (fx + u * s, fy + v * s);
                let mut canvas = self.canvas();
                canvas.polygon(
                    &[
                        p(1.0, 3.0),
                        p(6.0, 3.0),
                        p(7.5, 4.8),
                        p(15.0, 4.8),
                        p(15.0, 7.0),
                        p(1.0, 7.0),
                    ],
                    0xccff_ffff,
                );
                canvas.rounded_fill(
                    Rect {
                        x: gx + (1.0 * s) as i32,
                        y: gy + (6.0 * s) as i32,
                        width: (14.0 * s) as u32,
                        height: (8.0 * s) as u32,
                    },
                    (1.5 * s) as u32,
                    0xffff_ffff,
                );
            }
            "crystal.refract" => gear(&mut self.canvas(), gx, gy, glyph, 0xffff_ffff, 0xff5c_6270),
            _ => {
                let initial = label
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string();
                let size_px = (size * 9 / 16) as u16;
                let width = text_width(&initial, size_px);
                self.text(
                    x + (size as i32 - width) / 2,
                    y + (size as i32 - i32::from(size_px) * 5 / 4) / 2,
                    &initial,
                    size_px,
                    0xffff_ffff,
                );
            }
        }
    }
}

/// Gradient for a generated icon tile, stable per app ID.
fn tile_colors(id: &str) -> (u32, u32) {
    match id {
        "crystal.lattice" => (0xff4f_b4ff, 0xff17_6fe6),
        "crystal.onyx" => (0xff4a_4d57, 0xff1c_1d22),
        "crystal.refract" => (0xff9a_a0ac, 0xff5c_6270),
        _ => {
            const PALETTE: [(u32, u32); 6] = [
                (0xffff_8a65, 0xffe5_4a2f),
                (0xff7c_d992, 0xff2f_a556),
                (0xffb3_8cff, 0xff73_4be0),
                (0xffff_c94d, 0xffe0_9312),
                (0xff5e_d6d6, 0xff1f_9a9a),
                (0xffff_7eb6, 0xffd9_3d84),
            ];
            let hash = id.bytes().fold(0u32, |hash, byte| {
                hash.wrapping_mul(31).wrapping_add(u32::from(byte))
            });
            PALETTE[hash as usize % PALETTE.len()]
        }
    }
}

fn round_corners(pixels: &mut [u32], stride: u32, tile: Rect, radius: u32) {
    let mut mask = vec![0u32; tile.width as usize * tile.height as usize];
    Canvas::new(&mut mask, tile.width, tile.height).rounded_fill(
        Rect {
            x: 0,
            y: 0,
            width: tile.width,
            height: tile.height,
        },
        radius,
        0xffff_ffff,
    );
    for row in 0..tile.height {
        for column in 0..tile.width {
            let x = tile.x + column as i32;
            let y = tile.y + row as i32;
            if x < 0 || y < 0 || x >= stride as i32 {
                continue;
            }
            let index = y as usize * stride as usize + x as usize;
            let Some(pixel) = pixels.get_mut(index) else {
                continue;
            };
            let coverage = mask[(row * tile.width + column) as usize] >> 24;
            if coverage < 255 {
                let scale = |channel: u32| ((channel & 255) * coverage + 127) / 255;
                *pixel = (scale(*pixel >> 24) << 24)
                    | (scale(*pixel >> 16) << 16)
                    | (scale(*pixel >> 8) << 8)
                    | scale(*pixel);
            }
        }
    }
}

/// A settings gear in `color` with a `hole` coloured centre.
pub fn gear(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32, hole: u32) {
    let center = (x as f32 + size as f32 / 2.0, y as f32 + size as f32 / 2.0);
    let outer = size as f32 * 0.47;
    let body = size as f32 * 0.36;
    for tooth in 0..8 {
        let angle = tooth as f32 * std::f32::consts::PI / 4.0;
        let (sin, cos) = angle.sin_cos();
        canvas.line(
            (center.0 + cos * body, center.1 + sin * body),
            (center.0 + cos * outer, center.1 + sin * outer),
            size as f32 * 0.16,
            color,
        );
    }
    canvas.circle(center.0, center.1, body, color);
    canvas.circle(center.0, center.1, size as f32 * 0.15, hole);
}

/// Status icons drawn with the adaptive theme's text color.
pub fn status_icons(
    painter: &mut Painter,
    x: i32,
    y: i32,
    status: &crate::status::PanelStatus,
    tokens: &Tokens,
) -> i32 {
    let dim = rgba(tokens.text & 0xff_ffff, 70);
    let mut canvas = painter.canvas();
    icon::wifi(
        &mut canvas,
        x,
        y,
        16,
        status.network_bars(),
        tokens.text,
        dim,
    );
    let muted = status.audio.as_ref().is_some_and(|audio| audio.muted);
    icon::volume(
        &mut canvas,
        x + 24,
        y,
        16,
        status.volume_level(),
        muted,
        tokens.text,
    );
    let mut end = x + 40;
    if let Some(battery) = status.battery {
        let fill = if battery.percent <= 15 && !battery.charging {
            tokens.error
        } else {
            tokens.text
        };
        icon::battery(
            &mut canvas,
            x + 48,
            y,
            16,
            battery.percent,
            battery.charging,
            tokens.text,
            fill,
        );
        drop(canvas);
        end = painter.text(
            x + 68,
            y + 1,
            &format!("{}%", battery.percent),
            BODY - 1,
            tokens.text,
        );
    }
    end
}
