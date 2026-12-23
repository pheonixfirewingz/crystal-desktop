//! Font Awesome Free 6 SVG path parser, analytical rasterizer (via
//! `crystal_renderer::PathFiller`), and 1 MB per-process LRU icon mask cache.

use crystal_renderer::{AlphaMask, Canvas, Path, PathFiller, Transform2D};
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI};
use std::sync::Arc;

/// Per-process icon mask cache byte budget (256 KiB).
pub const ICON_CACHE_BUDGET: usize = 256 * 1024;

macro_rules! define_icons {
    ($(($variant:ident, $file:literal)),+ $(,)?) => {
        /// Shipped Font Awesome Free 6.5.2 glyph identifiers (`crates/crystal-ui/icons/`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum IconName {
            $( $variant, )+
        }

        impl IconName {
            pub const ALL: &'static [Self] = &[
                $( Self::$variant, )+
            ];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $file, )+
                }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $( $file => Some(Self::$variant), )+
                    _ => None,
                }
            }

            pub const fn svg_source(self) -> &'static str {
                match self {
                    $( Self::$variant => include_str!(concat!("../icons/", $file, ".svg")), )+
                }
            }
        }
    };
}

define_icons!(
    (ArrowDownAZ, "arrow-down-a-z"),
    (ArrowsRotate, "arrows-rotate"),
    (Bars, "bars"),
    (BackwardStep, "backward-step"),
    (BatteryEmpty, "battery-empty"),
    (BatteryFull, "battery-full"),
    (BatteryHalf, "battery-half"),
    (BatteryQuarter, "battery-quarter"),
    (BatteryThreeQuarters, "battery-three-quarters"),
    (Bell, "bell"),
    (Bluetooth, "bluetooth-b"),
    (Bolt, "bolt"),
    (Calculator, "calculator"),
    (Calendar, "calendar"),
    (Camera, "camera"),
    (Check, "check"),
    (ChevronLeft, "chevron-left"),
    (ChevronRight, "chevron-right"),
    (CircleHalfStroke, "circle-half-stroke"),
    (CircleInfo, "circle-info"),
    (Clock, "clock"),
    (Clone, "clone"),
    (Code, "code"),
    (ComputerMouse, "computer-mouse"),
    (Copy, "copy"),
    (Display, "display"),
    (Download, "download"),
    (Eject, "eject"),
    (Expand, "expand"),
    (Eye, "eye"),
    (File, "file"),
    (FileCirclePlus, "file-circle-plus"),
    (FileLines, "file-lines"),
    (FilePdf, "file-pdf"),
    (FileZipper, "file-zipper"),
    (Film, "film"),
    (Folder, "folder"),
    (ForwardStep, "forward-step"),
    (FolderPlus, "folder-plus"),
    (Gear, "gear"),
    (Globe, "globe"),
    (Grip, "grip"),
    (HardDrive, "hard-drive"),
    (Headphones, "headphones"),
    (House, "house"),
    (ICursor, "i-cursor"),
    (Image, "image"),
    (Keyboard, "keyboard"),
    (Language, "language"),
    (LayerGroup, "layer-group"),
    (Leaf, "leaf"),
    (Link, "link"),
    (List, "list"),
    (LocationDot, "location-dot"),
    (Lock, "lock"),
    (MagnifyingGlass, "magnifying-glass"),
    (Minus, "minus"),
    (Memory, "memory"),
    (Microchip, "microchip"),
    (Microphone, "microphone"),
    (MobileScreen, "mobile-screen"),
    (Moon, "moon"),
    (Opal, "opal"),
    (Music, "music"),
    (Paste, "paste"),
    (Pause, "pause"),
    (PenToSquare, "pen-to-square"),
    (Play, "play"),
    (Plus, "plus"),
    (PowerOff, "power-off"),
    (Print, "print"),
    (Quartz, "quartz"),
    (RightFromBracket, "right-from-bracket"),
    (RotateLeft, "rotate-left"),
    (RotateRight, "rotate-right"),
    (Scissors, "scissors"),
    (Server, "server"),
    (ShareNodes, "share-nodes"),
    (ShieldHalved, "shield-halved"),
    (Star, "star"),
    (Sun, "sun"),
    (TableCellsLarge, "table-cells-large"),
    (TableColumns, "table-columns"),
    (Terminal, "terminal"),
    (TrashCan, "trash-can"),
    (UniversalAccess, "universal-access"),
    (Maximize, "up-right-and-down-left-from-center"),
    (Usb, "usb"),
    (UserGroup, "user-group"),
    (UserPlus, "user-plus"),
    (Video, "video"),
    (VolumeHigh, "volume-high"),
    (VolumeLow, "volume-low"),
    (VolumeOff, "volume-off"),
    (VolumeXmark, "volume-xmark"),
    (Wifi, "wifi"),
    (WindowRestore, "window-restore"),
    (Xmark, "xmark"),
);

impl IconName {
    /// The battery glyph for a charge of `percent`, rounded to the nearest
    /// quarter: empty up to 10%, then a quarter, a half, three quarters, and
    /// full from 88%. The taskbar, Quick Settings, and the login screen all
    /// use it, so they agree at every charge.
    pub fn battery(percent: u8) -> Self {
        match percent {
            0..=10 => Self::BatteryEmpty,
            11..=37 => Self::BatteryQuarter,
            38..=62 => Self::BatteryHalf,
            63..=87 => Self::BatteryThreeQuarters,
            _ => Self::BatteryFull,
        }
    }
}

/// The glyph and colour for an app or window (`plan/ui_design_spec.md`,
/// "Icons"): Onyx `terminal` in `text`, Lattice `folder` in `#3d8bf2`,
/// Refract `gear` in `text 2`, Beryl `pen-to-square` in `#f0a01c`, and a
/// generic window glyph for everything else. The colours are icon data.
pub fn app_glyph(app_id: &str) -> (IconName, crate::theme::ColorToken) {
    use crate::theme::ColorToken;
    let id = app_id.to_ascii_lowercase();
    if id.contains("onyx") || id.contains("terminal") {
        (IconName::Terminal, ColorToken::Text)
    } else if id.contains("lattice") || id.contains("files") {
        (IconName::Folder, ColorToken::IconData(0x3d8bf2))
    } else if id.contains("refract") || id.contains("settings") {
        (IconName::Gear, ColorToken::Text2)
    } else if id.contains("beryl") || id.contains("notes") {
        (IconName::PenToSquare, ColorToken::IconData(0xf0a01c))
    } else if id.contains("opal") {
        (IconName::Opal, ColorToken::IconData(0xa855f7))
    } else if id.contains("quartz") || id.contains("task") {
        (IconName::Quartz, ColorToken::IconData(0x22a8a0))
    } else if id == "system" || id == "crystal" {
        (IconName::Bell, ColorToken::Accent)
    } else if id == "power" || id == "battery" {
        (
            IconName::BatteryThreeQuarters,
            ColorToken::IconData(0x22a85a),
        )
    } else if id == "network" {
        (IconName::Wifi, ColorToken::IconData(0x2f8ae6))
    } else if id.contains("browser")
        || id.contains("firefox")
        || id.contains("chrome")
        || id.contains("chromium")
        || id.contains("brave")
        || id.contains("zen")
        || id.contains("vivaldi")
    {
        (IconName::Globe, ColorToken::IconData(0x3d8bf2))
    } else if id.contains("code") || id.contains("ide") || id.contains("editor") {
        (IconName::Code, ColorToken::IconData(0x2f8ae6))
    } else if id.contains("music") || id.contains("spotify") || id.contains("audio") {
        (IconName::Music, ColorToken::IconData(0x22a85a))
    } else if id.contains("video") || id.contains("mpv") || id.contains("vlc") {
        (IconName::Film, ColorToken::IconData(0xf0a01c))
    } else if id.contains("image") || id.contains("photo") || id.contains("gimp") {
        (IconName::Image, ColorToken::IconData(0xa855f7))
    } else {
        (IconName::WindowRestore, ColorToken::Text2)
    }
}

/// Errors returned while parsing an SVG icon or path data string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgError {
    MissingPath,
    InvalidViewBox,
    UnexpectedCommand,
    InvalidNumber,
    InvalidFlag,
}

impl std::fmt::Display for SvgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for SvgError {}

/// Parsed SVG `viewBox` and combined [`Path`].
#[derive(Clone, Debug)]
pub struct ParsedSvg {
    pub view_box: (f32, f32, f32, f32),
    pub path: Path,
}

/// Parses an SVG document (extracting `viewBox` and every `<path d="...">`).
pub fn parse_svg(svg: &str) -> Result<ParsedSvg, SvgError> {
    let view_box = extract_view_box(svg)?;
    let mut path = Path::new();
    let mut found_path = false;
    let mut rest = svg;
    while let Some(tag_start) = rest.find("<path") {
        let after_tag = &rest[tag_start + 5..];
        let Some(tag_end) = after_tag.find('>') else {
            break;
        };
        let attrs = &after_tag[..tag_end];
        if let Some(d) = extract_attr(attrs, "d") {
            parse_svg_path(d, &mut path)?;
            found_path = true;
        }
        rest = &after_tag[tag_end + 1..];
    }
    if !found_path {
        return Err(SvgError::MissingPath);
    }
    Ok(ParsedSvg { view_box, path })
}

fn extract_view_box(svg: &str) -> Result<(f32, f32, f32, f32), SvgError> {
    let Some(svg_start) = svg.find("<svg") else {
        return Err(SvgError::InvalidViewBox);
    };
    let after = &svg[svg_start + 4..];
    let Some(svg_end) = after.find('>') else {
        return Err(SvgError::InvalidViewBox);
    };
    let attrs = &after[..svg_end];
    let Some(vb) = extract_attr(attrs, "viewBox") else {
        return Ok((0.0, 0.0, 512.0, 512.0));
    };
    let nums: Vec<f32> = vb
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<f32>().map_err(|_| SvgError::InvalidViewBox))
        .collect::<Result<_, _>>()?;
    if nums.len() != 4 || nums[2] <= 0.0 || nums[3] <= 0.0 {
        return Err(SvgError::InvalidViewBox);
    }
    Ok((nums[0], nums[1], nums[2], nums[3]))
}

fn extract_attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let kbytes = key.as_bytes();
    let mut i = 0;
    while i + kbytes.len() < bytes.len() {
        let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if prev_ok && &bytes[i..i + kbytes.len()] == kbytes {
            let mut j = i + kbytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let start = j + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != quote {
                        end += 1;
                    }
                    if end < bytes.len() {
                        return Some(&attrs[start..end]);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Parses the SVG path subset (`M/m L/l H/h V/v C/c S/s Q/q T/t A/a Z/z`)
/// into `out`, preserving subpaths and flattening elliptical arcs into cubics.
pub fn parse_svg_path(d: &str, out: &mut Path) -> Result<(), SvgError> {
    let mut reader = PathReader::new(d);
    let mut cur = (0.0f32, 0.0f32);
    let mut subpath_start = (0.0f32, 0.0f32);
    let mut last_cubic_ctrl: Option<(f32, f32)> = None;
    let mut last_quad_ctrl: Option<(f32, f32)> = None;
    let mut cmd: Option<u8> = None;

    loop {
        reader.skip_sep();
        if reader.is_eof() {
            break;
        }
        if let Some(next_cmd) = reader.peek_cmd() {
            reader.advance(1);
            cmd = Some(next_cmd);
        }
        let Some(c) = cmd else {
            return Err(SvgError::UnexpectedCommand);
        };
        match c {
            b'M' | b'm' => {
                let rel = c == b'm';
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let pt = if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                out.move_to(pt.0, pt.1);
                cur = pt;
                subpath_start = pt;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                // Per SVG spec, subsequent coordinate pairs after M/m are L/l.
                cmd = Some(if rel { b'l' } else { b'L' });
            }
            b'L' | b'l' => {
                let rel = c == b'l';
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let pt = if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                out.line_to(pt.0, pt.1);
                cur = pt;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'H' | b'h' => {
                let rel = c == b'h';
                let x = reader.read_number()?;
                let nx = if rel { cur.0 + x } else { x };
                out.line_to(nx, cur.1);
                cur.0 = nx;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'V' | b'v' => {
                let rel = c == b'v';
                let y = reader.read_number()?;
                let ny = if rel { cur.1 + y } else { y };
                out.line_to(cur.0, ny);
                cur.1 = ny;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'C' | b'c' => {
                let rel = c == b'c';
                let x1 = reader.read_number()?;
                let y1 = reader.read_number()?;
                let x2 = reader.read_number()?;
                let y2 = reader.read_number()?;
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let (c1, c2, end) = if rel {
                    (
                        (cur.0 + x1, cur.1 + y1),
                        (cur.0 + x2, cur.1 + y2),
                        (cur.0 + x, cur.1 + y),
                    )
                } else {
                    ((x1, y1), (x2, y2), (x, y))
                };
                out.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                cur = end;
                last_cubic_ctrl = Some(c2);
                last_quad_ctrl = None;
            }
            b'S' | b's' => {
                let rel = c == b's';
                let x2 = reader.read_number()?;
                let y2 = reader.read_number()?;
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let c1 = match last_cubic_ctrl {
                    Some(prev) => (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1),
                    None => cur,
                };
                let (c2, end) = if rel {
                    ((cur.0 + x2, cur.1 + y2), (cur.0 + x, cur.1 + y))
                } else {
                    ((x2, y2), (x, y))
                };
                out.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                cur = end;
                last_cubic_ctrl = Some(c2);
                last_quad_ctrl = None;
            }
            b'Q' | b'q' => {
                let rel = c == b'q';
                let x1 = reader.read_number()?;
                let y1 = reader.read_number()?;
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let (c1, end) = if rel {
                    ((cur.0 + x1, cur.1 + y1), (cur.0 + x, cur.1 + y))
                } else {
                    ((x1, y1), (x, y))
                };
                out.quad_to(c1.0, c1.1, end.0, end.1);
                cur = end;
                last_quad_ctrl = Some(c1);
                last_cubic_ctrl = None;
            }
            b'T' | b't' => {
                let rel = c == b't';
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let c1 = match last_quad_ctrl {
                    Some(prev) => (2.0 * cur.0 - prev.0, 2.0 * cur.1 - prev.1),
                    None => cur,
                };
                let end = if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                out.quad_to(c1.0, c1.1, end.0, end.1);
                cur = end;
                last_quad_ctrl = Some(c1);
                last_cubic_ctrl = None;
            }
            b'A' | b'a' => {
                let rel = c == b'a';
                let rx = reader.read_number()?;
                let ry = reader.read_number()?;
                let x_axis_rotation = reader.read_number()?;
                let large_arc = reader.read_flag()?;
                let sweep = reader.read_flag()?;
                let x = reader.read_number()?;
                let y = reader.read_number()?;
                let end = if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
                arc_to_cubics(out, cur, rx, ry, x_axis_rotation, large_arc, sweep, end);
                cur = end;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'Z' | b'z' => {
                out.close();
                cur = subpath_start;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                cmd = None;
            }
            _ => return Err(SvgError::UnexpectedCommand),
        }
    }
    Ok(())
}

/// Converts an SVG elliptical arc into cubic Bézier curves using W3C SVG 1.1
/// Appendix F.6.5 / F.6.6.
#[expect(
    clippy::too_many_arguments,
    reason = "SVG elliptical arc parameterization has seven scalar inputs per the spec"
)]
fn arc_to_cubics(
    out: &mut Path,
    start: (f32, f32),
    rx_in: f32,
    ry_in: f32,
    x_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
    end: (f32, f32),
) {
    let x1 = f64::from(start.0);
    let y1 = f64::from(start.1);
    let x2 = f64::from(end.0);
    let y2 = f64::from(end.1);
    if (x1 - x2).abs() <= 1e-6 && (y1 - y2).abs() <= 1e-6 {
        return;
    }
    let mut rx = f64::from(rx_in).abs();
    let mut ry = f64::from(ry_in).abs();
    if rx <= 1e-6 || ry <= 1e-6 {
        out.line_to(end.0, end.1);
        return;
    }

    let phi = f64::from(x_rot_deg).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    let dx2 = (x1 - x2) * 0.5;
    let dy2 = (y1 - y2) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let rx_sq = rx * rx;
    let ry_sq = ry * ry;
    let x1p_sq = x1p * x1p;
    let y1p_sq = y1p * y1p;

    // Ensure radii are large enough to bridge endpoints.
    let lambda = x1p_sq / rx_sq + y1p_sq / ry_sq;
    let (rx_sq, ry_sq) = if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx *= scale;
        ry *= scale;
        (rx * rx, ry * ry)
    } else {
        (rx_sq, ry_sq)
    };

    let num = (rx_sq * ry_sq - rx_sq * y1p_sq - ry_sq * x1p_sq).max(0.0);
    let den = rx_sq * y1p_sq + ry_sq * x1p_sq;
    let factor = if den <= 1e-12 {
        0.0
    } else {
        let sign = if large_arc == sweep { -1.0 } else { 1.0 };
        sign * (num / den).sqrt()
    };

    let cxp = factor * (rx * y1p / ry);
    let cyp = factor * -(ry * x1p / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + (x1 + x2) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (y1 + y2) * 0.5;

    let theta1 = vec_angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dtheta = vec_angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && dtheta > 0.0 {
        dtheta -= 2.0 * PI;
    } else if sweep && dtheta < 0.0 {
        dtheta += 2.0 * PI;
    }

    let segments = (dtheta.abs() / FRAC_PI_2).ceil().max(1.0) as usize;
    let delta = dtheta / segments as f64;
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let mut t = theta1;
    let (mut sin_t, mut cos_t) = t.sin_cos();
    for _ in 0..segments {
        let next_t = t + delta;
        let (sin_n, cos_n) = next_t.sin_cos();

        let p1x = cos_t - alpha * sin_t;
        let p1y = sin_t + alpha * cos_t;
        let p2x = cos_n + alpha * sin_n;
        let p2y = sin_n - alpha * cos_n;

        let map = |px: f64, py: f64| -> (f32, f32) {
            let ex = rx * px;
            let ey = ry * py;
            (
                (cos_phi * ex - sin_phi * ey + cx) as f32,
                (sin_phi * ex + cos_phi * ey + cy) as f32,
            )
        };
        let c1 = map(p1x, p1y);
        let c2 = map(p2x, p2y);
        let ep = map(cos_n, sin_n);
        out.cubic_to(c1.0, c1.1, c2.0, c2.1, ep.0, ep.1);

        t = next_t;
        sin_t = sin_n;
        cos_t = cos_n;
    }
}

fn vec_angle(ux: f64, uy: f64, vx: f64, vy: f64) -> f64 {
    let dot = ux * vx + uy * vy;
    let cross = ux * vy - uy * vx;
    cross.atan2(dot)
}

struct PathReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathReader<'a> {
    fn new(d: &'a str) -> Self {
        Self {
            bytes: d.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn advance(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.bytes.len());
    }

    fn skip_sep(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_cmd(&self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        match b {
            b'M' | b'm' | b'L' | b'l' | b'H' | b'h' | b'V' | b'v' | b'C' | b'c' | b'S' | b's'
            | b'Q' | b'q' | b'T' | b't' | b'A' | b'a' | b'Z' | b'z' => Some(b),
            _ => None,
        }
    }

    fn read_flag(&mut self) -> Result<bool, SvgError> {
        self.skip_sep();
        let b = *self.bytes.get(self.pos).ok_or(SvgError::InvalidFlag)?;
        match b {
            b'0' => {
                self.pos += 1;
                Ok(false)
            }
            b'1' => {
                self.pos += 1;
                Ok(true)
            }
            _ => Err(SvgError::InvalidFlag),
        }
    }

    fn read_number(&mut self) -> Result<f32, SvgError> {
        self.skip_sep();
        let start = self.pos;
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            saw_digit = true;
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            }
        }
        if !saw_digit {
            return Err(SvgError::InvalidNumber);
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                exp_digits = true;
                self.pos += 1;
            }
            if !exp_digits {
                self.pos = exp_start;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| SvgError::InvalidNumber)?;
        slice.parse::<f32>().map_err(|_| SvgError::InvalidNumber)
    }
}

/// Cached 8-bit coverage mask for a rasterized icon glyph.
#[derive(Clone, Debug)]
pub struct CachedIconMask {
    pub width: u32,
    pub height: u32,
    pub alpha: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum IconKey {
    Builtin(IconName),
    Custom(u64),
}

type CacheKey = (IconKey, u16);

struct LruNode {
    key: CacheKey,
    mask: CachedIconMask,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

const ENTRY_OVERHEAD: usize =
    std::mem::size_of::<Option<LruNode>>() + std::mem::size_of::<(CacheKey, usize)>();

/// Per-process bounded 1 MB LRU cache for Font Awesome icon masks.
pub struct IconCache {
    nodes: Vec<Option<LruNode>>,
    free: Vec<usize>,
    index: HashMap<CacheKey, usize>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    max_bytes: usize,
    parsed_paths: HashMap<IconName, ParsedSvg>,
    filler: PathFiller,
    mask_scratch: AlphaMask,
}

impl std::fmt::Debug for IconCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconCache")
            .field("entries", &self.index.len())
            .field("bytes", &self.bytes)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl IconCache {
    pub fn new() -> Self {
        Self::with_budget(ICON_CACHE_BUDGET)
    }

    pub fn with_budget(max_bytes: usize) -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            index: HashMap::new(),
            head: None,
            tail: None,
            bytes: 0,
            max_bytes,
            parsed_paths: HashMap::new(),
            filler: PathFiller::new(),
            mask_scratch: AlphaMask::default(),
        }
    }

    pub fn cache_bytes(&self) -> usize {
        self.bytes
    }

    pub fn cache_budget(&self) -> usize {
        self.max_bytes
    }

    pub fn cached_icons(&self) -> usize {
        self.index.len()
    }

    pub fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        while self.bytes > self.max_bytes {
            if !self.evict_lru() {
                break;
            }
        }
        if self.index.is_empty() {
            self.nodes.clear();
            self.free.clear();
        }
    }

    /// Returns (and caches) a square `px_size × px_size` alpha mask for `icon`,
    /// preserving aspect ratio and centering inside the square box.
    pub fn rasterize(&mut self, icon: IconName, px_size: u16) -> CachedIconMask {
        let key = (IconKey::Builtin(icon), px_size);
        if let Some(hit) = self.get(&key) {
            return hit;
        }
        if px_size == 0 {
            return CachedIconMask {
                width: 0,
                height: 0,
                alpha: Arc::from([]),
            };
        }
        if !self.parsed_paths.contains_key(&icon)
            && let Ok(parsed) = parse_svg(icon.svg_source())
        {
            self.parsed_paths.insert(icon, parsed);
        }
        let Some(parsed) = self.parsed_paths.get(&icon) else {
            return CachedIconMask {
                width: 0,
                height: 0,
                alpha: Arc::from([]),
            };
        };
        let mask = rasterize_svg_into(parsed, px_size, &mut self.filler, &mut self.mask_scratch);
        self.insert(key, mask.clone());
        mask
    }

    /// Rasterizes and caches a custom parsed SVG under `custom_id` at `px_size`.
    pub fn rasterize_custom(
        &mut self,
        custom_id: u64,
        parsed: &ParsedSvg,
        px_size: u16,
    ) -> CachedIconMask {
        let key = (IconKey::Custom(custom_id), px_size);
        if let Some(hit) = self.get(&key) {
            return hit;
        }
        if px_size == 0 {
            return CachedIconMask {
                width: 0,
                height: 0,
                alpha: Arc::from([]),
            };
        }
        let mask = rasterize_svg_into(parsed, px_size, &mut self.filler, &mut self.mask_scratch);
        self.insert(key, mask.clone());
        mask
    }

    /// Draws `icon` at `(x, y)` in a square box of `px_size × px_size` tinted
    /// with premultiplied ARGB `color`.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas<'_>,
        x: i32,
        y: i32,
        icon: IconName,
        px_size: u16,
        color: u32,
    ) {
        if px_size == 0 || (color >> 24) == 0 {
            return;
        }
        let mask = self.rasterize(icon, px_size);
        if mask.width > 0 && mask.height > 0 {
            canvas.blit_mask(x, y, mask.width, mask.height, &mask.alpha, color);
        }
    }

    fn get(&mut self, key: &CacheKey) -> Option<CachedIconMask> {
        let slot = *self.index.get(key)?;
        self.promote(slot);
        Some(self.nodes[slot].as_ref()?.mask.clone())
    }

    fn insert(&mut self, key: CacheKey, mask: CachedIconMask) {
        if let Some(&slot) = self.index.get(&key) {
            self.promote(slot);
            return;
        }
        let entry_bytes = mask.alpha.len() + ENTRY_OVERHEAD;
        if entry_bytes > self.max_bytes {
            return;
        }
        while self.bytes + entry_bytes > self.max_bytes {
            if !self.evict_lru() {
                break;
            }
        }
        let old_head = self.head;
        let node = LruNode {
            key,
            mask,
            bytes: entry_bytes,
            prev: None,
            next: old_head,
        };
        let slot = if let Some(free_slot) = self.free.pop() {
            self.nodes[free_slot] = Some(node);
            free_slot
        } else {
            let new_slot = self.nodes.len();
            self.nodes.push(Some(node));
            new_slot
        };
        if let Some(h) = old_head
            && let Some(head_node) = self.nodes[h].as_mut()
        {
            head_node.prev = Some(slot);
        }
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
        self.index.insert(key, slot);
        self.bytes += entry_bytes;
    }

    fn promote(&mut self, slot: usize) {
        if self.head == Some(slot) {
            return;
        }
        let Some(node) = self.nodes[slot].as_ref() else {
            return;
        };
        let prev = node.prev;
        let next = node.next;

        if let Some(p) = prev
            && let Some(prev_node) = self.nodes[p].as_mut()
        {
            prev_node.next = next;
        }
        if let Some(n) = next
            && let Some(next_node) = self.nodes[n].as_mut()
        {
            next_node.prev = prev;
        } else {
            self.tail = prev;
        }

        let old_head = self.head;
        if let Some(node) = self.nodes[slot].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        if let Some(h) = old_head
            && let Some(head_node) = self.nodes[h].as_mut()
        {
            head_node.prev = Some(slot);
        }
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
    }

    fn evict_lru(&mut self) -> bool {
        let Some(slot) = self.tail else {
            return false;
        };
        let Some(node) = self.nodes[slot].take() else {
            return false;
        };
        self.index.remove(&node.key);
        self.bytes = self.bytes.saturating_sub(node.bytes);
        self.free.push(slot);
        self.tail = node.prev;
        if let Some(p) = node.prev
            && let Some(prev_node) = self.nodes[p].as_mut()
        {
            prev_node.next = None;
        } else {
            self.head = None;
        }
        true
    }
}

fn rasterize_svg_into(
    parsed: &ParsedSvg,
    px_size: u16,
    filler: &mut PathFiller,
    mask: &mut AlphaMask,
) -> CachedIconMask {
    let size = u32::from(px_size).min(1024);
    let (vx, vy, vw, vh) = parsed.view_box;
    let max_dim = vw.max(vh).max(1.0);
    let scale = size as f32 / max_dim;
    let tx = (size as f32 - vw * scale) * 0.5 - vx * scale;
    let ty = (size as f32 - vh * scale) * 0.5 - vy * scale;
    mask.resize(size, size);
    filler.fill_mask_transformed(
        &parsed.path,
        Transform2D::scale_translate(scale, scale, tx, ty),
        mask,
    );
    CachedIconMask {
        width: size,
        height: size,
        alpha: Arc::from(mask.pixels()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_fontawesome_svg_parses_and_rasterizes() {
        let mut cache = IconCache::new();
        assert!(IconName::ALL.len() >= 70);
        for &icon in IconName::ALL {
            let parsed = parse_svg(icon.svg_source())
                .unwrap_or_else(|err| panic!("failed to parse {}: {err}", icon.as_str()));
            assert!(!parsed.path.is_empty(), "empty path for {}", icon.as_str());
            let mask = cache.rasterize(icon, 24);
            assert_eq!((mask.width, mask.height), (24, 24));
            assert!(
                mask.alpha.iter().any(|&a| a > 128),
                "no opaque coverage in {}",
                icon.as_str()
            );
        }
        assert!(cache.cache_bytes() <= ICON_CACHE_BUDGET);
    }

    #[test]
    fn svg_path_parser_handles_all_commands_compact_arcs_and_smooth_curves() {
        // Test M/m, L/l, H/h, V/v, C/c, S/s, Q/q, T/t, A/a (compact flags), Z/z.
        let mut path = Path::new();
        let d = "M10 10 L40 10 h10 v10 l-10 10 H20 V20 \
                 C20 15,25 15,30 20 s10 5 10 0 \
                 Q45 10 50 15 t10 0 \
                 A12 12 0 0112 12 a8 8 0 100 16 z";
        parse_svg_path(d, &mut path).unwrap();
        assert!(!path.is_empty());

        let mut mask = AlphaMask::new(80, 60);
        let mut filler = PathFiller::new();
        filler.fill_mask(&path, &mut mask);
        assert!(mask.pixels().iter().any(|&a| a > 0));

        // Verify compact scientific notation and negative numbers without whitespace.
        let mut sci = Path::new();
        parse_svg_path("M1e1-2.5 L20.5-10.25z", &mut sci).unwrap();
        assert!(!sci.is_empty());

        // Verify circle-info.svg produces hollow inner cutouts inside the 'i' dot and stem
        // while keeping solid ring/gap pixels opaque.
        let mut cache = IconCache::new();
        let info = cache.rasterize(IconName::CircleInfo, 32);
        // Top-left corner outside circle is 0; ring pixel near top is opaque.
        assert_eq!(info.alpha[0], 0);
        assert!(info.alpha[4 * 32 + 16] > 200);
        // Inside 'i' dot (y=10) and 'i' stem (y=18) are hollow cutouts; y=13 between them is solid.
        assert!(info.alpha[10 * 32 + 16] < 64);
        assert!(info.alpha[13 * 32 + 16] > 200);
        assert!(info.alpha[18 * 32 + 16] < 64);
    }

    #[test]
    fn icon_cache_enforces_one_megabyte_budget_and_lru_order() {
        // Tight budget test for LRU eviction order.
        let entry_size = 32 * 32 + ENTRY_OVERHEAD;
        let mut tight = IconCache::with_budget(entry_size * 2);
        tight.rasterize(IconName::Folder, 32);
        tight.rasterize(IconName::Terminal, 32);
        assert_eq!(tight.cached_icons(), 2);
        // Touch Folder so Terminal becomes LRU.
        tight.rasterize(IconName::Folder, 32);
        tight.rasterize(IconName::Gear, 32);
        assert_eq!(tight.cached_icons(), 2);
        assert!(
            tight
                .index
                .contains_key(&(IconKey::Builtin(IconName::Folder), 32))
        );
        assert!(
            tight
                .index
                .contains_key(&(IconKey::Builtin(IconName::Gear), 32))
        );
        assert!(
            !tight
                .index
                .contains_key(&(IconKey::Builtin(IconName::Terminal), 32))
        );

        // Stress full budget with large sizes across all icons.
        let mut cache = IconCache::new();
        assert_eq!(cache.cache_budget(), ICON_CACHE_BUDGET);
        for &size in &[24u16, 48, 96, 160] {
            for &icon in IconName::ALL {
                cache.rasterize(icon, size);
                assert!(
                    cache.cache_bytes() <= ICON_CACHE_BUDGET,
                    "icon cache {} exceeded budget {} at size {}",
                    cache.cache_bytes(),
                    ICON_CACHE_BUDGET,
                    size
                );
            }
        }
        assert!(cache.cache_bytes() > ICON_CACHE_BUDGET / 2);
    }
}
