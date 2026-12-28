//! Picture files for display: format sniffing, decoding of the formats
//! Crystal reads itself (PNG through `png`, JPEG and BMP in-house), the
//! EXIF-style orientation of a picture, and drawing a zoomed and turned
//! picture into the damaged part of a canvas without a scaled copy.

use crate::image::{ArgbImage, Frame, decode_png_frames};
use crate::{Canvas, Rect, bilinear_mix, over, scale_argb};
use std::io;

/// A picture file format, recognised by its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    Png,
    Jpeg,
    Bmp,
    WebP,
    JpegXl,
    Svg,
}

impl PictureFormat {
    /// The format of a file starting with `head` (its first 512 bytes or
    /// fewer). SVG is recognised by an `<svg` element near the start, or
    /// gzip data (SVGZ) when `extension` says so.
    pub fn sniff(head: &[u8], extension: Option<&str>) -> Option<Self> {
        if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some(Self::Png);
        }
        if head.starts_with(&[0xff, 0xd8, 0xff]) {
            return Some(Self::Jpeg);
        }
        if head.starts_with(b"BM") && head.len() >= 18 {
            return Some(Self::Bmp);
        }
        if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
            return Some(Self::WebP);
        }
        if head.starts_with(&[0xff, 0x0a])
            || head.starts_with(&[
                0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
            ])
        {
            return Some(Self::JpegXl);
        }
        let extension = extension.map(str::to_ascii_lowercase);
        if head.starts_with(&[0x1f, 0x8b]) && extension.as_deref() == Some("svgz") {
            return Some(Self::Svg);
        }
        let text = String::from_utf8_lossy(head);
        if text.contains("<svg") {
            return Some(Self::Svg);
        }
        None
    }

    /// File extensions (lower case) that usually hold a picture.
    pub const EXTENSIONS: &'static [&'static str] = &[
        "png", "jpg", "jpeg", "jpe", "jfif", "bmp", "dib", "webp", "jxl", "svg", "svgz",
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Bmp => "BMP",
            Self::WebP => "WebP",
            Self::JpegXl => "JPEG XL",
            Self::Svg => "SVG",
        }
    }
}

/// How a stored picture is turned for display: a mirror across the
/// vertical axis (applied first), then `quarter_turns` clockwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Orientation {
    pub quarter_turns: u8,
    pub mirrored: bool,
}

impl Orientation {
    pub const UPRIGHT: Self = Self {
        quarter_turns: 0,
        mirrored: false,
    };

    /// The EXIF/TIFF orientation tag value (1–8); others are upright.
    pub fn from_exif(value: u8) -> Self {
        let (quarter_turns, mirrored) = match value {
            2 => (0, true),
            3 => (2, false),
            4 => (2, true),
            5 => (3, true),
            6 => (1, false),
            7 => (1, true),
            8 => (3, false),
            _ => (0, false),
        };
        Self {
            quarter_turns,
            mirrored,
        }
    }

    pub fn rotated_clockwise(self) -> Self {
        Self {
            quarter_turns: (self.quarter_turns + 1) % 4,
            ..self
        }
    }

    pub fn rotated_counterclockwise(self) -> Self {
        Self {
            quarter_turns: (self.quarter_turns + 3) % 4,
            ..self
        }
    }

    /// Whether width and height trade places on screen.
    pub fn swaps_axes(self) -> bool {
        self.quarter_turns % 2 == 1
    }

    /// A copy of `image` turned as shown on screen (for copying or saving;
    /// display never needs one).
    pub fn apply(self, image: &ArgbImage) -> ArgbImage {
        let (w, h) = (image.width as usize, image.height as usize);
        let (width, height) = self.size(image.width, image.height);
        let turns = self.quarter_turns % 4;
        let mut pixels = Vec::with_capacity(w * h);
        for oy in 0..height as usize {
            for ox in 0..width as usize {
                // Undo the turn, then the mirror (see `Canvas::draw_image`).
                let (x, y) = match turns {
                    0 => (ox, oy),
                    1 => (oy, h - 1 - ox),
                    2 => (w - 1 - ox, h - 1 - oy),
                    _ => (w - 1 - oy, ox),
                };
                let x = if self.mirrored { w - 1 - x } else { x };
                pixels.push(image.pixels[y * w + x]);
            }
        }
        ArgbImage {
            width,
            height,
            pixels,
        }
    }

    /// The displayed size of a `width`×`height` stored picture.
    pub fn size(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// A decoded picture and how it should be turned for display: one frame,
/// or an animation's frames (already composited) and how many times it
/// plays (0: forever).
#[derive(Debug)]
pub struct Picture {
    pub frames: Vec<Frame>,
    pub loops: u32,
    pub orientation: Orientation,
}

impl Picture {
    pub fn still(image: ArgbImage, orientation: Orientation) -> Self {
        Self {
            frames: vec![Frame {
                image,
                delay: std::time::Duration::ZERO,
            }],
            loops: 0,
            orientation,
        }
    }

    /// The first frame.
    pub fn image(&self) -> &ArgbImage {
        &self.frames[0].image
    }

    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }
}

/// Decodes a PNG (animated too), JPEG, or BMP file held in `data` (the
/// formats Crystal reads without help), refusing pictures of more than
/// `max_pixels`.
pub fn decode_picture(data: &[u8], max_pixels: usize) -> io::Result<Picture> {
    match PictureFormat::sniff(&data[..data.len().min(512)], None) {
        Some(PictureFormat::Png) => {
            let decoded = decode_png_frames(data, max_pixels)?;
            Ok(Picture {
                frames: decoded.frames,
                loops: decoded.loops,
                orientation: Orientation::UPRIGHT,
            })
        }
        Some(PictureFormat::Jpeg) => {
            let jpeg = crate::jpeg::decode_jpeg(data, max_pixels)?;
            Ok(Picture::still(
                jpeg.image,
                Orientation::from_exif(jpeg.orientation),
            ))
        }
        Some(PictureFormat::Bmp) => Ok(Picture::still(
            crate::bmp::decode_bmp(data, max_pixels)?,
            Orientation::UPRIGHT,
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not a PNG, JPEG, or BMP file",
        )),
    }
}

/// Decodes a PNG, JPEG, or BMP file held in `data`, shrunk by a whole
/// factor (box-averaged) to the smallest size that still covers
/// `cover_width`×`cover_height`, and to at most `max_pixels`. Its first
/// frame is taken and its orientation applied. Plain PNGs are shrunk row by
/// row as they decode, so even very large ones never need more than the
/// result; other pictures are decoded whole first, which is refused past
/// `max_source_pixels`. For wallpapers, which are drawn at screen size.
pub fn decode_picture_to_cover(
    data: &[u8],
    cover_width: u32,
    cover_height: u32,
    max_pixels: usize,
    max_source_pixels: usize,
) -> io::Result<ArgbImage> {
    let (cover_width, cover_height) = (cover_width.max(1), cover_height.max(1));
    if PictureFormat::sniff(&data[..data.len().min(512)], None) == Some(PictureFormat::Png)
        && let Some(image) = streamed_png(data, cover_width, cover_height, max_pixels)?
    {
        return Ok(image);
    }
    let mut picture = match jpeg_reduction(data, cover_width, cover_height) {
        // DCT scaling: a JPEG comes out of the decoder already shrunk.
        Some(reduce) => {
            let jpeg = crate::jpeg::decode_jpeg_reduced(data, max_source_pixels, reduce)?;
            Picture::still(jpeg.image, Orientation::from_exif(jpeg.orientation))
        }
        None => decode_picture(data, max_source_pixels)?,
    };
    let image = if picture.orientation == Orientation::UPRIGHT {
        // The first frame, moved out rather than copied.
        picture.frames.swap_remove(0).image
    } else {
        picture.orientation.apply(picture.image())
    };
    drop(picture);
    let factor = shrink_factor(
        image.width,
        image.height,
        cover_width,
        cover_height,
        max_pixels,
    )?;
    if factor == 1 {
        return Ok(image);
    }
    let (width, height) = (image.width / factor, image.height / factor);
    let mut shrunk = BoxShrink::new(image.width, factor);
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for row in image
        .pixels
        .chunks_exact(image.width as usize)
        .take((height * factor) as usize)
    {
        shrunk.add_row(row, &mut pixels);
    }
    Ok(ArgbImage {
        width,
        height,
        pixels,
    })
}

/// For a JPEG in `data`, the DCT scaling (1, 2, 4, or 8) that keeps it
/// covering `cover_width`×`cover_height` whichever way its orientation
/// turns it. `None` for other formats.
fn jpeg_reduction(data: &[u8], cover_width: u32, cover_height: u32) -> Option<u32> {
    if PictureFormat::sniff(&data[..data.len().min(512)], None) != Some(PictureFormat::Jpeg) {
        return None;
    }
    let (width, height) = crate::jpeg::jpeg_size(data)?;
    let factor = (width / cover_width)
        .min(height / cover_height)
        .min(width / cover_height)
        .min(height / cover_width);
    Some(match factor {
        8.. => 8,
        4..=7 => 4,
        2 | 3 => 2,
        _ => 1,
    })
}

/// The width and height a PNG, JPEG, or BMP file in `data` declares,
/// before any orientation, without decoding it.
pub fn picture_size(data: &[u8]) -> Option<(u32, u32)> {
    let be = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let le = |at: usize| Some(i32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let size = match PictureFormat::sniff(&data[..data.len().min(512)], None)? {
        PictureFormat::Png if data.get(12..16) == Some(b"IHDR") => (be(16)?, be(20)?),
        PictureFormat::Jpeg => crate::jpeg::jpeg_size(data)?,
        // A 12-byte OS/2 core header has 16-bit sizes; the rest 32-bit.
        PictureFormat::Bmp if le(14)? == 12 => {
            let half = |at: usize| {
                Some(u32::from(u16::from_le_bytes(
                    data.get(at..at + 2)?.try_into().ok()?,
                )))
            };
            (half(18)?, half(20)?)
        }
        PictureFormat::Bmp => (le(18)?.unsigned_abs(), le(22)?.unsigned_abs()),
        _ => return None,
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// The whole factor that shrinks `width`×`height` as far as it can while
/// still covering `cover_width`×`cover_height`, and then far enough to
/// hold at most `max_pixels`.
fn shrink_factor(
    width: u32,
    height: u32,
    cover_width: u32,
    cover_height: u32,
    max_pixels: usize,
) -> io::Result<u32> {
    if width == 0 || height == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "empty picture"));
    }
    let mut factor = (width / cover_width).min(height / cover_height).max(1);
    while (width / factor) as usize * (height / factor) as usize > max_pixels {
        factor += 1;
    }
    if width / factor == 0 || height / factor == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the picture is too long and thin to show",
        ));
    }
    Ok(factor)
}

/// Averages `factor`×`factor` boxes of premultiplied pixels, one source
/// row at a time. Columns and rows past the last whole box are dropped.
struct BoxShrink {
    factor: u32,
    sums: Vec<[u32; 4]>,
    rows: u32,
}

impl BoxShrink {
    fn new(width: u32, factor: u32) -> Self {
        Self {
            factor,
            sums: vec![[0; 4]; (width / factor) as usize],
            rows: 0,
        }
    }

    /// Adds a source row; every `factor` rows, a shrunk row goes to `out`.
    fn add_row(&mut self, row: &[u32], out: &mut Vec<u32>) {
        let factor = self.factor as usize;
        for (sum, chunk) in self.sums.iter_mut().zip(row.chunks_exact(factor)) {
            for &pixel in chunk {
                for (channel, total) in sum.iter_mut().enumerate() {
                    *total += (pixel >> (24 - channel * 8)) & 0xff;
                }
            }
        }
        self.rows += 1;
        if self.rows < self.factor {
            return;
        }
        let count = self.factor * self.factor;
        for sum in &mut self.sums {
            out.push(sum.iter().enumerate().fold(0, |pixel, (channel, total)| {
                pixel | ((total + count / 2) / count) << (24 - channel * 8)
            }));
            *sum = [0; 4];
        }
        self.rows = 0;
    }
}

/// A non-interlaced, still PNG shrunk while it decodes; `None` for one
/// that is interlaced or animated, which is decoded whole instead.
fn streamed_png(
    data: &[u8],
    cover_width: u32,
    cover_height: u32,
    max_pixels: usize,
) -> io::Result<Option<ArgbImage>> {
    let mut decoder = png::Decoder::new(io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(crate::image::png_error)?;
    let info = reader.info();
    if info.interlaced || info.animation_control.is_some() {
        return Ok(None);
    }
    let (width, height) = (info.width, info.height);
    let factor = shrink_factor(width, height, cover_width, cover_height, max_pixels)?;
    let (out_width, out_height) = (width / factor, height / factor);
    let color = reader.output_color_type().0;
    let mut shrunk = BoxShrink::new(width, factor);
    let mut pixels = Vec::with_capacity(out_width as usize * out_height as usize);
    for _ in 0..out_height * factor {
        let row = reader
            .next_row()
            .map_err(crate::image::png_error)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "PNG ends early"))?;
        let row = crate::image::png_pixels(row.data(), color)?;
        if row.len() != width as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PNG row has an inconsistent byte count",
            ));
        }
        shrunk.add_row(&row, &mut pixels);
    }
    Ok(Some(ArgbImage {
        width: out_width,
        height: out_height,
        pixels,
    }))
}

/// Where and how large a picture is drawn: its displayed top-left corner
/// at physical `(x, y)` and `scale` physical pixels per picture pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub orientation: Orientation,
}

/// The source pixels behind one row or column of the target: one pixel
/// (`a`), two to interpolate (`a`, `b`, weight `f` of 256 on `b`), or the
/// box `a..b`.
#[derive(Clone, Copy, Default)]
struct Span {
    a: u32,
    b: u32,
    f: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Nearest,
    Bilinear,
    Box,
}

/// Source spans for target pixels `start..start + count` along an axis of
/// `length` source pixels, the picture starting at `origin`.
fn spans(
    filter: Filter,
    start: i32,
    count: u32,
    origin: f64,
    scale: f64,
    length: u32,
    reversed: bool,
) -> Vec<Span> {
    let last = length - 1;
    let half = 0.5 / scale;
    (0..count)
        .map(|i| {
            let t = (f64::from(start) + f64::from(i) + 0.5 - origin) / scale;
            let u = if reversed { f64::from(length) - t } else { t };
            match filter {
                Filter::Nearest => Span {
                    a: (u.floor().max(0.0) as u32).min(last),
                    ..Span::default()
                },
                Filter::Bilinear => {
                    let c = (u - 0.5).max(0.0);
                    let a = (c.floor() as u32).min(last);
                    Span {
                        a,
                        b: (a + 1).min(last),
                        f: ((c - c.floor()) * 256.0) as u32,
                    }
                }
                Filter::Box => {
                    let lo = ((u - half).floor().max(0.0) as u32).min(last);
                    let hi = ((u + half).ceil().max(0.0) as u32).clamp(lo + 1, length);
                    Span { a: lo, b: hi, f: 0 }
                }
            }
        })
        .collect()
}

impl Canvas<'_> {
    /// Draws `image` over the canvas as `placement` says, inside the clip:
    /// box-averaged while it shrinks, bilinear up to 3×, and in sharp
    /// pixels beyond. Only clipped pixels are computed.
    pub fn draw_image(&mut self, image: &ArgbImage, placement: Placement) {
        let (width, height) = (image.width, image.height);
        if width == 0
            || height == 0
            || image.pixels.len() != width as usize * height as usize
            || placement.scale.is_nan()
            || placement.scale <= 0.0
        {
            return;
        }
        let orientation = placement.orientation;
        let (shown_width, shown_height) = orientation.size(width, height);
        let scale = placement.scale;
        let left = placement.x.floor();
        let top = placement.y.floor();
        let right = (placement.x + f64::from(shown_width) * scale).ceil();
        let bottom = (placement.y + f64::from(shown_height) * scale).ceil();
        let shape = Rect {
            x: left.max(f64::from(i32::MIN / 2)) as i32,
            y: top.max(f64::from(i32::MIN / 2)) as i32,
            width: (right - left).clamp(0.0, f64::from(u32::MAX / 2)) as u32,
            height: (bottom - top).clamp(0.0, f64::from(u32::MAX / 2)) as u32,
        };
        let Some(target) = shape.intersect(self.clip) else {
            return;
        };
        let filter = if scale < 1.0 {
            Filter::Box
        } else if scale >= 3.0
            || (scale == 1.0 && placement.x.fract() == 0.0 && placement.y.fract() == 0.0)
        {
            Filter::Nearest
        } else {
            Filter::Bilinear
        };
        let swap = orientation.swaps_axes();
        let turns = orientation.quarter_turns % 4;
        let x_reversed = orientation.mirrored ^ (turns >= 2);
        let y_reversed = turns == 1 || turns == 2;
        // Columns of the target walk the source's x axis, or its y axis
        // when the picture is turned a quarter.
        let (column_length, column_reversed, row_length, row_reversed) = if swap {
            (height, y_reversed, width, x_reversed)
        } else {
            (width, x_reversed, height, y_reversed)
        };
        let columns = spans(
            filter,
            target.x,
            target.width,
            placement.x,
            scale,
            column_length,
            column_reversed,
        );
        let rows = spans(
            filter,
            target.y,
            target.height,
            placement.y,
            scale,
            row_length,
            row_reversed,
        );
        let source = &image.pixels;
        let stride = width as usize;
        let at = |x: u32, y: u32| source[y as usize * stride + x as usize];
        let opacity = self.opacity;
        let canvas_width = self.width as usize;
        for (row, row_span) in rows.iter().enumerate() {
            let line = (target.y as usize + row) * canvas_width + target.x as usize;
            let out = &mut self.pixels[line..line + target.width as usize];
            for (pixel, column_span) in out.iter_mut().zip(&columns) {
                let (xs, ys) = if swap {
                    (row_span, column_span)
                } else {
                    (column_span, row_span)
                };
                let mut color = match filter {
                    Filter::Nearest => at(xs.a, ys.a),
                    Filter::Bilinear => bilinear_mix(
                        [
                            at(xs.a, ys.a),
                            at(xs.b, ys.a),
                            at(xs.a, ys.b),
                            at(xs.b, ys.b),
                        ],
                        xs.f,
                        ys.f,
                    ),
                    Filter::Box => {
                        let mut sum = [0u32; 4];
                        for y in ys.a..ys.b {
                            let base = y as usize * stride;
                            for &p in &source[base + xs.a as usize..base + xs.b as usize] {
                                sum[0] += p >> 24;
                                sum[1] += (p >> 16) & 0xff;
                                sum[2] += (p >> 8) & 0xff;
                                sum[3] += p & 0xff;
                            }
                        }
                        let count = (xs.b - xs.a) * (ys.b - ys.a);
                        let avg = |total: u32| (total + count / 2) / count;
                        avg(sum[0]) << 24 | avg(sum[1]) << 16 | avg(sum[2]) << 8 | avg(sum[3])
                    }
                };
                if opacity < 255 {
                    color = scale_argb(color, opacity);
                }
                *pixel = if color >> 24 == 255 {
                    color
                } else {
                    over(color, *pixel)
                };
            }
        }
        self.push_damage(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32) -> ArgbImage {
        ArgbImage {
            width,
            height,
            pixels: (0..width * height).map(|i| 0xff00_0000 | i).collect(),
        }
    }

    fn draw(orientation: Orientation, image: &ArgbImage) -> Vec<u32> {
        let (w, h) = orientation.size(image.width, image.height);
        let mut pixels = vec![0u32; (w * h) as usize];
        let mut canvas = Canvas::new(&mut pixels, w, h);
        canvas.draw_image(
            image,
            Placement {
                x: 0.0,
                y: 0.0,
                scale: 1.0,
                orientation,
            },
        );
        pixels.iter().map(|p| p & 0xff_ffff).collect()
    }

    #[test]
    fn sniffs_formats() {
        assert_eq!(
            PictureFormat::sniff(b"\x89PNG\r\n\x1a\n....", None),
            Some(PictureFormat::Png)
        );
        assert_eq!(
            PictureFormat::sniff(b"RIFF\0\0\0\0WEBPVP8 ", None),
            Some(PictureFormat::WebP)
        );
        assert_eq!(
            PictureFormat::sniff(&[0xff, 0x0a, 0], None),
            Some(PictureFormat::JpegXl)
        );
        assert_eq!(
            PictureFormat::sniff(b"<?xml version=\"1.0\"?>\n<svg xmlns=", None),
            Some(PictureFormat::Svg)
        );
        assert_eq!(PictureFormat::sniff(b"hello", Some("svg")), None);
    }

    #[test]
    fn exif_orientations_turn_and_mirror() {
        // 3×2 stored: 0 1 2 / 3 4 5.
        let picture = image(3, 2);
        assert_eq!(
            draw(Orientation::from_exif(1), &picture),
            [0, 1, 2, 3, 4, 5]
        );
        assert_eq!(
            draw(Orientation::from_exif(2), &picture),
            [2, 1, 0, 5, 4, 3]
        );
        assert_eq!(
            draw(Orientation::from_exif(3), &picture),
            [5, 4, 3, 2, 1, 0]
        );
        assert_eq!(
            draw(Orientation::from_exif(4), &picture),
            [3, 4, 5, 0, 1, 2]
        );
        // Turned a quarter clockwise: 3 0 / 4 1 / 5 2.
        assert_eq!(
            draw(Orientation::from_exif(6), &picture),
            [3, 0, 4, 1, 5, 2]
        );
        assert_eq!(
            draw(Orientation::from_exif(8), &picture),
            [2, 5, 1, 4, 0, 3]
        );
        // Transpose and transverse.
        assert_eq!(
            draw(Orientation::from_exif(5), &picture),
            [0, 3, 1, 4, 2, 5]
        );
        assert_eq!(
            draw(Orientation::from_exif(7), &picture),
            [5, 2, 4, 1, 3, 0]
        );
    }

    #[test]
    fn applying_an_orientation_matches_drawing_it() {
        let picture = image(3, 2);
        for exif in 1..=8 {
            let orientation = Orientation::from_exif(exif);
            let turned: Vec<u32> = orientation
                .apply(&picture)
                .pixels
                .iter()
                .map(|p| p & 0xff_ffff)
                .collect();
            assert_eq!(turned, draw(orientation, &picture), "EXIF {exif}");
        }
    }

    #[test]
    fn shrinking_box_averages() {
        let picture = ArgbImage {
            width: 2,
            height: 2,
            pixels: vec![0xff000000, 0xffffffff, 0xffffffff, 0xff000000],
        };
        let mut pixels = vec![0u32; 1];
        let mut canvas = Canvas::new(&mut pixels, 1, 1);
        canvas.draw_image(
            &picture,
            Placement {
                x: 0.0,
                y: 0.0,
                scale: 0.5,
                orientation: Orientation::UPRIGHT,
            },
        );
        assert_eq!(pixels[0], 0xff808080);
    }

    #[test]
    fn decodes_a_png_through_the_shared_entry() {
        let png = crate::encode_png(2, 1, &[0xffff0000, 0x80000080]).unwrap();
        let picture = decode_picture(&png, 16).unwrap();
        assert_eq!(picture.image().pixels, [0xffff0000, 0x80000080]);
        assert!(!picture.is_animated());
        assert!(decode_picture(&png, 1).is_err());
    }
}

#[cfg(test)]
mod cover_tests {
    use super::*;

    #[test]
    fn large_pictures_shrink_to_cover_the_screen() {
        // 1000x600 grey PNG on a 300x100 screen: factor min(3, 6) = 3.
        let png = crate::encode_png(1000, 600, &vec![0xff80_8080; 600_000]).unwrap();
        let image = decode_picture_to_cover(&png, 300, 100, 1 << 20, 1 << 20).unwrap();
        assert_eq!((image.width, image.height), (333, 200));
        assert!(image.pixels.iter().all(|&p| p == 0xff80_8080));
        // The pixel cap shrinks further.
        let image = decode_picture_to_cover(&png, 300, 100, 10_000, 1 << 20).unwrap();
        assert!(image.pixels.len() <= 10_000);
        assert!(image.width >= 100);
        // A small picture is kept as it is.
        let image = decode_picture_to_cover(&png, 1920, 1080, 1 << 20, 1 << 20).unwrap();
        assert_eq!((image.width, image.height), (1000, 600));
    }

    #[test]
    fn reads_sizes_without_decoding() {
        let png = crate::encode_png(5, 3, &[0; 15]).unwrap();
        assert_eq!(picture_size(&png), Some((5, 3)));
        let jpeg = include_bytes!("../testdata/gradient-progressive.jpg");
        assert_eq!(picture_size(jpeg), Some((37, 21)));
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0; 12]);
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&7i32.to_le_bytes());
        bmp.extend_from_slice(&(-4i32).to_le_bytes());
        assert_eq!(picture_size(&bmp), Some((7, 4)));
        assert_eq!(picture_size(b"not a picture"), None);
    }

    #[test]
    fn a_jpeg_cover_is_shrunk_while_decoding() {
        let jpeg = include_bytes!("../testdata/gradient-progressive.jpg");
        assert_eq!(jpeg_reduction(jpeg, 9, 5), Some(2));
        assert_eq!(jpeg_reduction(jpeg, 4, 2), Some(4));
        assert_eq!(jpeg_reduction(jpeg, 37, 21), Some(1));
        let full = decode_picture_to_cover(jpeg, 37, 21, 1 << 20, 1 << 20).unwrap();
        assert_eq!((full.width, full.height), (37, 21));
        // Halved (rounded up) to 19×11 while decoding, then box-shrunk.
        let small = decode_picture_to_cover(jpeg, 9, 5, 1 << 20, 1 << 20).unwrap();
        assert_eq!((small.width, small.height), (9, 5));
    }
}
