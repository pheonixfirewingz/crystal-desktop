//! SVG 1.1, with the parts of SVG 2 files use: a drawing is laid out and
//! painted at the size it is wanted. Scripts, animation, and foreign
//! objects are left out, and nothing outside the file is read but fonts.

mod filter;
mod geometry;
mod paint;
mod raster;
mod render;
mod style;
mod text;
mod value;
mod xml;

use crate::ArgbImage;
use crate::deflate::Inflate;
use geometry::Matrix;
use paint::Layer;
use raster::Area;
use render::{Renderer, State};
use std::borrow::Cow;
use std::io;
use style::Style;
use value::{Length, Unit, view_box};
use xml::Document;

/// The most a compressed drawing may unpack to.
const MAX_BYTES: usize = 64 << 20;
/// The size of a drawing that gives none (section 7.2, as browsers do it).
const DEFAULT_SIZE: (f64, f64) = (300.0, 150.0);

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// A drawing's bytes, unpacked if they are compressed (SVGZ).
fn unpacked(data: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    if data.starts_with(&[0x1f, 0x8b]) {
        return Inflate::gzip(data)?.read_all(MAX_BYTES).map(Cow::Owned);
    }
    if data.len() > MAX_BYTES {
        return Err(invalid("The drawing is too large."));
    }
    Ok(Cow::Borrowed(data))
}

fn open(data: &[u8]) -> io::Result<Document> {
    let document = xml::parse(&xml::text(&unpacked(data)?))?;
    match document.nodes.first() {
        Some(root) if root.name == "svg" && root.is_svg => Ok(document),
        _ => Err(invalid("This is not an SVG drawing.")),
    }
}

/// Whether `data` begins like a drawing.
pub(crate) fn looks_like_svg(data: &[u8]) -> bool {
    if data.starts_with(&[0x1f, 0x8b]) {
        // Only the start is unpacked.
        let mut head = vec![0; 4096];
        let read = Inflate::gzip(data).and_then(|mut data| data.read(&mut head));
        return read.is_ok_and(|length| has_root(&head[..length]));
    }
    has_root(&data[..data.len().min(4096)])
}

fn has_root(head: &[u8]) -> bool {
    let text = xml::text(head);
    text.trim_start().starts_with('<') && text.contains("<svg")
        || text.contains(":svg") && text.contains("http://www.w3.org/2000/svg")
}

/// The size of a document's drawing in CSS pixels; `None` if it says it
/// has none.
fn size_of(document: &Document) -> Option<(f64, f64)> {
    let root = &document.nodes[0];
    let mut sheet = style::Sheet::default();
    for (at, node) in document.nodes.iter().enumerate() {
        if node.name == "style" && node.is_svg {
            sheet.add(&document.text_of(at));
        }
    }
    let root_style = Style::default().child(document, &sheet, 0);
    let view = root.attribute("viewBox").and_then(view_box);
    let given = |name: &str| {
        root_style
            .geometry
            .length(name)
            .or_else(|| root.attribute(name).and_then(Length::parse))
    };
    let empty = |name: &str| given(name).is_some_and(|length| length.value <= 0.0);
    if empty("width") || empty("height") {
        return None;
    }
    let side = |name: &str| {
        let length = given(name)?;
        // A share of a page there is none of.
        (length.unit != Unit::Percent)
            .then(|| length.resolve(16.0, 0.0))
            .filter(|&side| side > 0.0 && side.is_finite())
    };
    let ratio = view.map(|view| view.width() / view.height());
    Some(match (side("width"), side("height"), ratio) {
        (Some(width), Some(height), _) => (width, height),
        (Some(width), None, Some(ratio)) => (width, width / ratio),
        (None, Some(height), Some(ratio)) => (height * ratio, height),
        (Some(width), None, None) => (width, DEFAULT_SIZE.1),
        (None, Some(height), None) => (DEFAULT_SIZE.0, height),
        (None, None, _) => view.map_or(DEFAULT_SIZE, |view| (view.width(), view.height())),
    })
}

/// The size a drawing says it is, in CSS pixels.
pub(crate) fn size(data: &[u8]) -> Option<(f32, f32)> {
    let (width, height) = size_of(&open(data).ok()?)?;
    Some((width as f32, height as f32))
}

/// Draws `data` as many times its own size as `scale` says when given that
/// size, and returns that size too.
pub(crate) fn render(
    data: &[u8],
    scale: impl FnOnce((f32, f32)) -> f32,
    max_pixels: usize,
    nested: usize,
) -> io::Result<(ArgbImage, (f32, f32))> {
    let document = open(data)?;
    let (width, height) = size_of(&document).ok_or(invalid("The drawing has no size."))?;
    let own = (width as f32, height as f32);
    let scale = f64::from(scale(own));
    let side = |size: f64| (size * scale).round().max(1.0);
    let (across, down) = (side(width), side(height));
    if !scale.is_finite() || across * down > max_pixels as f64 || across.max(down) > 65535.0 {
        return Err(invalid("The drawing is too large."));
    }
    let area = Area {
        x0: 0,
        y0: 0,
        x1: across as i32,
        y1: down as i32,
    };
    let mut layer = Layer::new(area);
    let mut renderer = Renderer::new(&document, nested);
    let state = State::new(
        Matrix::scale(across / width, down / height),
        (width, height),
    );

    renderer.root(&mut layer, &Style::default(), &state)?;
    let image = ArgbImage {
        width: across as u32,
        height: down as u32,
        pixels: layer.pixels,
    };
    Ok((image, own))
}

/// Draws the SVG (or SVGZ) file in `data` as many times its own size, in
/// CSS pixels, as `scale` says when given that size. Drawings of more than
/// `max_pixels` are refused.
pub fn decode_svg(
    data: &[u8],
    scale: impl FnOnce((f32, f32)) -> f32,
    max_pixels: usize,
) -> io::Result<ArgbImage> {
    render(data, scale, max_pixels, 0).map(|(image, _)| image)
}

/// The size, in CSS pixels, the SVG file in `data` gives itself.
pub fn svg_size(data: &[u8]) -> Option<(f32, f32)> {
    size(data)
}

/// The contents of a `data:` address.
fn data_url(address: &str) -> Option<Vec<u8>> {
    let address = address.trim();
    let start = address.get(..5)?;
    if !start.eq_ignore_ascii_case("data:") {
        return None;
    }
    let (kind, body) = address[5..].split_once(',')?;
    let mut bytes = Vec::with_capacity(body.len());
    let mut rest = body.bytes();
    while let Some(byte) = rest.next() {
        let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
        bytes.push(if byte == b'%' {
            (digit(rest.next())? * 16 + digit(rest.next())?) as u8
        } else {
            byte
        });
    }
    if !kind.trim_end().to_ascii_lowercase().ends_with(";base64") {
        return Some(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let (mut held, mut bits) = (0u32, 0);
    for byte in bytes {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ if byte.is_ascii_whitespace() => continue,
            _ => return None,
        };
        held = held << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(body: &str) -> Vec<u32> {
        let source =
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'>{body}</svg>");
        decode_svg(source.as_bytes(), |_| 1.0, 16).unwrap().pixels
    }

    #[test]
    fn data_addresses_are_read() {
        assert_eq!(data_url("data:;base64,aGVsbG8="), Some(b"hello".to_vec()));
        assert_eq!(data_url("data:text/plain,a%20b"), Some(b"a b".to_vec()));
        assert_eq!(data_url("file:///etc/passwd"), None);
        assert_eq!(data_url("ééé"), None);
    }

    #[test]
    fn sizes_come_from_what_is_given() {
        let size = |attributes: &str| {
            let root = format!("<svg xmlns='http://www.w3.org/2000/svg' {attributes}/>");
            svg_size(root.as_bytes()).unwrap()
        };
        assert_eq!(size("width='10' height='20'"), (10.0, 20.0));
        assert_eq!(size("width='1in' viewBox='0 0 2 1'"), (96.0, 48.0));
        assert_eq!(size("width='100%' viewBox='0 0 7 5'"), (7.0, 5.0));
        assert_eq!(size(""), (300.0, 150.0));
    }

    #[test]
    fn shapes_are_painted_in_order() {
        let pixels = draw(
            "<rect width='4' height='4' fill='red'/><rect width='2' height='4' fill='#00f' opacity='.5'/>",
        );
        assert_eq!(pixels[3], 0xffff_0000);
        let [a, r, _, b] = pixels[0].to_be_bytes();
        assert_eq!(a, 255);
        assert!(r.abs_diff(127) <= 1 && b.abs_diff(128) <= 1);
    }

    #[test]
    fn styles_clips_and_masks_apply() {
        let pixels = draw(
            "<style>.a{fill:#0f0}</style>
             <clipPath id='c'><rect width='2' height='4'/></clipPath>
             <mask id='m' maskUnits='userSpaceOnUse' x='0' y='0' width='4' height='4'>
               <rect width='4' height='2' fill='white'/></mask>
             <rect class='a' width='4' height='4' clip-path='url(#c)' mask='url(#m)'/>",
        );
        assert_eq!(pixels[0], 0xff00_ff00);
        assert_eq!((pixels[2], pixels[8]), (0, 0));
    }

    #[test]
    fn a_flood_fills_its_region() {
        let pixels = draw(
            "<filter id='f' x='0' y='0' width='1' height='1'><feFlood flood-color='#123456'/></filter>
             <rect width='4' height='4' filter='url(#f)'/>",
        );
        assert!(pixels.iter().all(|&pixel| {
            let [a, r, g, b] = pixel.to_be_bytes();
            a == 255 && r.abs_diff(0x12) < 8 && g.abs_diff(0x34) < 4 && b.abs_diff(0x56) < 3
        }));
    }

    #[test]
    fn drawings_that_use_themselves_end() {
        draw("<g id='a'><use href='#a'/></g>");
        draw("<g id='a'><use href='#b'/></g><g id='b'><use href='#a'/></g>");
        draw(
            "<pattern id='p' width='1' height='1'><rect width='4' height='4' fill='url(#p)'/></pattern><rect width='4' height='4' fill='url(#p)'/>",
        );
    }

    #[test]
    fn too_large_and_malformed_are_refused() {
        let source = b"<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'/>";
        assert!(decode_svg(source, |_| 1.0, 80).is_err());
        assert!(decode_svg(source, |_| f32::NAN, 1000).is_err());
        assert!(decode_svg(b"<html/>", |_| 1.0, 80).is_err());
        assert!(decode_svg(b"", |_| 1.0, 80).is_err());
    }
}
