//! QR codes: an encoder for short byte strings (versions 1–10, error
//! correction level M, up to 213 bytes) and [`QrView`], which draws one.
//!
//! Refract shows the Wi-Fi hotspot's join code with it, so a phone camera
//! joins without typing the password.
use crate::event::Breakpoint;
use crate::geom::{Constraints, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::TextEngine;
use crate::theme::Theme;
use crate::tree::{Node, WidgetState};
use crate::widgets::{CustomDiff, CustomWidget};
use crystal_renderer::Canvas;
use std::any::Any;
use std::sync::Arc;

/// Per version 1–10 at level M: total codewords, error correction
/// codewords per block, and blocks.
const VERSIONS: [(usize, usize, usize); 10] = [
    (26, 10, 1),
    (44, 16, 1),
    (70, 26, 1),
    (100, 18, 2),
    (134, 24, 2),
    (172, 16, 4),
    (196, 18, 4),
    (242, 22, 4),
    (292, 22, 5),
    (346, 26, 5),
];

/// Alignment pattern centres per version.
const ALIGNMENT: [&[usize]; 10] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
];

/// A QR code's modules, row by row; `true` is dark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrCode {
    size: usize,
    modules: Vec<bool>,
}

impl QrCode {
    /// Encodes `data` in byte mode, or `None` when it is too long.
    pub fn encode(data: &[u8]) -> Option<Self> {
        let version = (1..=VERSIONS.len()).find(|&version| {
            let (total, ecc, blocks) = VERSIONS[version - 1];
            4 + count_bits(version) + data.len() * 8 <= (total - ecc * blocks) * 8
        })?;
        let codewords = codewords(version, data);
        let mut qr = Builder::new(version);
        qr.function_patterns();
        qr.place(&codewords);
        let mask = (0..8)
            .min_by_key(|&mask| {
                let mut trial = qr.clone();
                trial.apply_mask(mask);
                trial.format_bits(mask);
                trial.penalty()
            })
            .unwrap_or(0);
        qr.apply_mask(mask);
        qr.format_bits(mask);
        Some(Self {
            size: qr.size,
            modules: qr.modules,
        })
    }

    /// Modules per side, without the quiet zone.
    pub fn size(&self) -> usize {
        self.size
    }

    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x]
    }
}

/// How a Wi-Fi network authenticates, as the join code names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiAuth {
    Open,
    Wep,
    /// WPA, WPA2 and WPA3 personal: phones read all of them as `T:WPA`.
    Wpa,
}

/// The join code for a Wi-Fi network, as phone cameras read it. `hidden`
/// tells the phone to probe for a network that does not broadcast its name.
pub fn wifi_join_text(ssid: &str, auth: WifiAuth, password: &str, hidden: bool) -> String {
    let escape = |text: &str| {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if matches!(c, '\\' | ';' | ',' | ':' | '"') {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    let mut text = String::from("WIFI:");
    match auth {
        WifiAuth::Open => text.push_str("T:nopass;"),
        WifiAuth::Wep => text.push_str("T:WEP;"),
        WifiAuth::Wpa => text.push_str("T:WPA;"),
    }
    text.push_str("S:");
    text.push_str(&escape(ssid));
    text.push(';');
    if auth != WifiAuth::Open {
        text.push_str("P:");
        text.push_str(&escape(password));
        text.push(';');
    }
    if hidden {
        text.push_str("H:true;");
    }
    text.push(';');
    text
}

fn count_bits(version: usize) -> usize {
    if version < 10 { 8 } else { 16 }
}

/// The data and error correction codewords, interleaved.
fn codewords(version: usize, data: &[u8]) -> Vec<u8> {
    let (total, ecc_len, blocks) = VERSIONS[version - 1];
    let capacity = total - ecc_len * blocks;
    let mut bits = Bits::default();
    bits.push(0b0100, 4);
    bits.push(data.len() as u32, count_bits(version));
    for &byte in data {
        bits.push(u32::from(byte), 8);
    }
    let terminator = (capacity * 8 - bits.len).min(4);
    bits.push(0, terminator);
    let pad = (8 - bits.len % 8) % 8;
    bits.push(0, pad);
    let mut bytes = bits.bytes;
    for pad in [0xEC, 0x11].into_iter().cycle() {
        if bytes.len() >= capacity {
            break;
        }
        bytes.push(pad);
    }
    let divisor = rs_divisor(ecc_len);
    let short_blocks = blocks - total % blocks;
    let short_len = total / blocks;
    let mut split = Vec::with_capacity(blocks);
    let mut start = 0;
    for block in 0..blocks {
        let len = short_len - ecc_len + usize::from(block >= short_blocks);
        let mut data = bytes[start..start + len].to_vec();
        start += len;
        let ecc = rs_remainder(&data, &divisor);
        if block < short_blocks {
            // A placeholder so every block has the same length; skipped
            // when interleaving.
            data.push(0);
        }
        data.extend(ecc);
        split.push(data);
    }
    let mut out = Vec::with_capacity(total);
    for i in 0..=short_len {
        for (block, codewords) in split.iter().enumerate() {
            if (i != short_len - ecc_len || block >= short_blocks)
                && let Some(&byte) = codewords.get(i)
            {
                out.push(byte);
            }
        }
    }
    out
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    len: usize,
}

impl Bits {
    fn push(&mut self, value: u32, count: usize) {
        for i in (0..count).rev() {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> i) & 1 == 1 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 0x80 >> (self.len % 8);
            }
            self.len += 1;
        }
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            product ^= a;
        }
        let carry = a & 0x80 != 0;
        a <<= 1;
        if carry {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    product
}

/// The Reed–Solomon generator polynomial of `degree`, leading term
/// dropped.
fn rs_divisor(degree: usize) -> Vec<u8> {
    let mut divisor = vec![0u8; degree];
    divisor[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            divisor[j] = gf_mul(divisor[j], root);
            if j + 1 < degree {
                divisor[j] ^= divisor[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    divisor
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut remainder = vec![0u8; divisor.len()];
    for &byte in data {
        let factor = byte ^ remainder.remove(0);
        remainder.push(0);
        for (r, &d) in remainder.iter_mut().zip(divisor) {
            *r ^= gf_mul(d, factor);
        }
    }
    remainder
}

#[derive(Clone)]
struct Builder {
    version: usize,
    size: usize,
    modules: Vec<bool>,
    function: Vec<bool>,
}

impl Builder {
    fn new(version: usize) -> Self {
        let size = 17 + 4 * version;
        Self {
            version,
            size,
            modules: vec![false; size * size],
            function: vec![false; size * size],
        }
    }

    fn set(&mut self, x: usize, y: usize, dark: bool) {
        let index = y * self.size + x;
        self.modules[index] = dark;
        self.function[index] = true;
    }

    fn function_patterns(&mut self) {
        let size = self.size;
        for i in 0..size {
            self.set(6, i, i % 2 == 0);
            self.set(i, 6, i % 2 == 0);
        }
        for (x, y) in [(3, 3), (size - 4, 3), (3, size - 4)] {
            for dy in -4i32..=4 {
                for dx in -4i32..=4 {
                    let (xx, yy) = (x as i32 + dx, y as i32 + dy);
                    if (0..size as i32).contains(&xx) && (0..size as i32).contains(&yy) {
                        let distance = dx.abs().max(dy.abs());
                        self.set(xx as usize, yy as usize, distance != 2 && distance != 4);
                    }
                }
            }
        }
        let centres = ALIGNMENT[self.version - 1];
        let last = centres.len().saturating_sub(1);
        for (i, &x) in centres.iter().enumerate() {
            for (j, &y) in centres.iter().enumerate() {
                if (i == 0 && j == 0) || (i == 0 && j == last) || (i == last && j == 0) {
                    continue;
                }
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        self.set(
                            (x as i32 + dx) as usize,
                            (y as i32 + dy) as usize,
                            dx.abs().max(dy.abs()) != 1,
                        );
                    }
                }
            }
        }
        // Reserve the format areas; the real bits come with the mask.
        self.format_bits(0);
        if self.version >= 7 {
            let mut remainder = self.version as u32;
            for _ in 0..12 {
                remainder = (remainder << 1) ^ ((remainder >> 11) * 0x1F25);
            }
            let bits = (self.version as u32) << 12 | remainder;
            for i in 0..18 {
                let dark = (bits >> i) & 1 == 1;
                let a = size - 11 + i % 3;
                let b = i / 3;
                self.set(a, b, dark);
                self.set(b, a, dark);
            }
        }
    }

    /// Level M's format bits for `mask`, in both copies, and the dark
    /// module.
    fn format_bits(&mut self, mask: u32) {
        let data = mask; // Level M is 0b00.
        let mut remainder = data;
        for _ in 0..10 {
            remainder = (remainder << 1) ^ ((remainder >> 9) * 0x537);
        }
        let bits = ((data << 10) | remainder) ^ 0x5412;
        let bit = |i: usize| (bits >> i) & 1 == 1;
        let size = self.size;
        for i in 0..6 {
            self.set(8, i, bit(i));
        }
        self.set(8, 7, bit(6));
        self.set(8, 8, bit(7));
        self.set(7, 8, bit(8));
        for i in 9..15 {
            self.set(14 - i, 8, bit(i));
        }
        for i in 0..8 {
            self.set(size - 1 - i, 8, bit(i));
        }
        for i in 8..15 {
            self.set(8, size - 15 + i, bit(i));
        }
        self.set(8, size - 8, true);
    }

    fn place(&mut self, codewords: &[u8]) {
        let size = self.size;
        let total = codewords.len() * 8;
        let mut i = 0;
        let mut right = size as i32 - 1;
        while right >= 1 {
            if right == 6 {
                right = 5;
            }
            for vertical in 0..size {
                for j in 0..2 {
                    let x = (right - j) as usize;
                    let upward = (right + 1) & 2 == 0;
                    let y = if upward {
                        size - 1 - vertical
                    } else {
                        vertical
                    };
                    let index = y * size + x;
                    if !self.function[index] && i < total {
                        self.modules[index] = (codewords[i >> 3] >> (7 - (i & 7))) & 1 == 1;
                        i += 1;
                    }
                }
            }
            right -= 2;
        }
    }

    fn apply_mask(&mut self, mask: u32) {
        let size = self.size;
        for y in 0..size {
            for x in 0..size {
                let flip = match mask {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => (x / 3 + y / 2) % 2 == 0,
                    5 => x * y % 2 + x * y % 3 == 0,
                    6 => (x * y % 2 + x * y % 3) % 2 == 0,
                    _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
                };
                let index = y * size + x;
                if flip && !self.function[index] {
                    self.modules[index] = !self.modules[index];
                }
            }
        }
    }

    /// The standard's penalty score: long runs, 2×2 blocks, finder-like
    /// patterns, and dark/light imbalance.
    fn penalty(&self) -> usize {
        let size = self.size;
        let at = |x: usize, y: usize| self.modules[y * size + x];
        let mut score = 0;
        for transpose in [false, true] {
            for a in 0..size {
                let line: Vec<bool> = (0..size)
                    .map(|b| if transpose { at(a, b) } else { at(b, a) })
                    .collect();
                let mut run = 1;
                for b in 1..=size {
                    if b < size && line[b] == line[b - 1] {
                        run += 1;
                        continue;
                    }
                    if run >= 5 {
                        score += run - 2;
                    }
                    run = 1;
                }
                const FINDER: [bool; 7] = [true, false, true, true, true, false, true];
                for start in 0..size.saturating_sub(6) {
                    if line[start..start + 7] != FINDER {
                        continue;
                    }
                    let light = |range: std::ops::Range<usize>| range.into_iter().all(|i| !line[i]);
                    let before = start >= 4 && light(start - 4..start);
                    let after = start + 11 <= size && light(start + 7..start + 11);
                    if before || after {
                        score += 40;
                    }
                }
            }
        }
        for y in 0..size - 1 {
            for x in 0..size - 1 {
                let c = at(x, y);
                if c == at(x + 1, y) && c == at(x, y + 1) && c == at(x + 1, y + 1) {
                    score += 3;
                }
            }
        }
        let dark = self.modules.iter().filter(|&&dark| dark).count();
        let total = size * size;
        let k = (dark * 20)
            .abs_diff(total * 10)
            .div_ceil(total)
            .saturating_sub(1);
        score + k * 10
    }
}

/// Draws a QR code, dark modules on a white card with the four-module
/// quiet zone readers need. The colours are fixed: cameras read dark on
/// light, whatever the theme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrView {
    code: QrCode,
    /// Logical side length, quiet zone included.
    side: u16,
}

impl QrView {
    pub fn new(code: QrCode, side: u16) -> Self {
        Self { code, side }
    }

    pub fn node<Msg>(self) -> Node<Msg> {
        Node::custom(Arc::new(self))
    }
}

impl CustomWidget for QrView {
    fn tag(&self) -> u64 {
        0x5152_434F_4445_0001 // "QRCODE"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, _rect: Rect) -> CustomDiff {
        match next.as_any().downcast_ref::<Self>() {
            Some(next) if next.side != self.side => CustomDiff::Layout,
            Some(next) if next == self => CustomDiff::None,
            Some(_) => CustomDiff::PaintAll,
            None => CustomDiff::Layout,
        }
    }

    fn measure(
        &self,
        constraints: Constraints,
        _scale: Scale,
        _breakpoint: Breakpoint,
        _text: &TextEngine,
        _theme: &Theme,
    ) -> Size {
        let side = f32::from(self.side);
        constraints.constrain(Size::new(side, side))
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _breakpoint: Breakpoint,
        _state: &WidgetState,
        _theme: &Theme,
        _text: &mut TextEngine,
        _icons: &mut IconCache,
    ) {
        const WHITE: u32 = 0xFFFF_FFFF;
        const BLACK: u32 = 0xFF00_0000;
        let px = scale.to_physical_rect(rect);
        let side = px.width.min(px.height);
        if side == 0 {
            return;
        }
        canvas.fill(
            crystal_renderer::Rect {
                x: px.x,
                y: px.y,
                width: side,
                height: side,
            },
            WHITE,
        );
        // Whole pixels per module keep every edge sharp.
        let modules = self.code.size() as u32 + 8;
        let unit = side / modules;
        if unit == 0 {
            return;
        }
        let inset = ((side - unit * modules) / 2 + unit * 4) as i32;
        let (origin_x, origin_y) = (px.x + inset, px.y + inset);
        for y in 0..self.code.size() {
            let mut x = 0;
            while x < self.code.size() {
                if !self.code.dark(x, y) {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < self.code.size() && self.code.dark(x, y) {
                    x += 1;
                }
                canvas.fill(
                    crystal_renderer::Rect {
                        x: origin_x + (start as u32 * unit) as i32,
                        y: origin_y + (y as u32 * unit) as i32,
                        width: (x - start) as u32 * unit,
                        height: unit,
                    },
                    BLACK,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascii(code: &QrCode) -> String {
        let mut out = String::new();
        for y in 0..code.size() {
            for x in 0..code.size() {
                out.push(if code.dark(x, y) { '#' } else { '.' });
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn picks_the_smallest_version() {
        assert_eq!(QrCode::encode(b"hello").unwrap().size(), 21);
        assert_eq!(QrCode::encode(&[b'a'; 14]).unwrap().size(), 21);
        assert_eq!(QrCode::encode(&[b'a'; 15]).unwrap().size(), 25);
        assert_eq!(QrCode::encode(&[b'a'; 213]).unwrap().size(), 57);
        assert!(QrCode::encode(&[b'a'; 214]).is_none());
    }

    #[test]
    fn draws_finders_timing_and_the_dark_module() {
        let code = QrCode::encode(b"WIFI:T:WPA;S:crystal;P:tidy-lamp-42;;").unwrap();
        let size = code.size();
        for (x, y) in [(0, 0), (size - 7, 0), (0, size - 7)] {
            assert!(code.dark(x, y) && code.dark(x + 6, y + 6) && code.dark(x + 3, y + 3));
            assert!(!code.dark(x + 1, y + 1) && !code.dark(x + 5, y + 5));
        }
        for i in 8..size - 8 {
            assert_eq!(code.dark(i, 6), i % 2 == 0);
            assert_eq!(code.dark(6, i), i % 2 == 0);
        }
        assert!(code.dark(8, size - 8));
    }

    #[test]
    fn computes_reed_solomon_like_the_standard() {
        // The worked example of ISO/IEC 18004 annex I: "01234567" at
        // version 1-M.
        let data = [
            0x10, 0x20, 0x0C, 0x56, 0x61, 0x80, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11,
            0xEC, 0x11,
        ];
        assert_eq!(
            rs_remainder(&data, &rs_divisor(10)),
            [0xA5, 0x24, 0xD4, 0xC1, 0xED, 0x36, 0xC7, 0x87, 0x2C, 0x55]
        );
    }

    #[test]
    fn escapes_wifi_join_text() {
        assert_eq!(
            wifi_join_text("Café;1", WifiAuth::Wpa, "a:b\\c", false),
            "WIFI:T:WPA;S:Café\\;1;P:a\\:b\\\\c;;"
        );
        assert_eq!(
            wifi_join_text("Open", WifiAuth::Open, "", false),
            "WIFI:T:nopass;S:Open;;"
        );
        assert_eq!(
            wifi_join_text("Old", WifiAuth::Wep, "abcde", true),
            "WIFI:T:WEP;S:Old;P:abcde;H:true;;"
        );
    }

    /// Writes codes as PGM images for an external decoder:
    /// `CRYSTAL_QR_OUT=dir cargo test -p crystal-ui qr::tests::export -- --ignored`.
    #[test]
    #[ignore = "writes images for an external decoder"]
    fn export() {
        let dir = std::path::PathBuf::from(std::env::var("CRYSTAL_QR_OUT").unwrap());
        let mut samples: Vec<Vec<u8>> = vec![
            b"hello".to_vec(),
            wifi_join_text("crystal", WifiAuth::Wpa, "tidy-lamp-42", false).into_bytes(),
            "Wi-Fi “Café” ✓".as_bytes().to_vec(),
        ];
        for len in (1..=213).step_by(4) {
            samples.push((0..len).map(|i| b'!' + (i * 7 % 90) as u8).collect());
        }
        for (n, sample) in samples.iter().enumerate() {
            let code = QrCode::encode(sample).unwrap();
            let unit = 8;
            let side = (code.size() + 8) * unit;
            let mut pgm = format!("P5 {side} {side} 255\n").into_bytes();
            for y in 0..side {
                for x in 0..side {
                    let (mx, my) = ((x / unit) as i64 - 4, (y / unit) as i64 - 4);
                    let dark = mx >= 0 && my >= 0 && code.dark(mx as usize, my as usize);
                    pgm.push(if dark { 0 } else { 255 });
                }
            }
            std::fs::write(dir.join(format!("{n}.pgm")), pgm).unwrap();
            std::fs::write(dir.join(format!("{n}.txt")), sample).unwrap();
            let _ = ascii(&code);
        }
    }
}
