//! Picture files for display: format sniffing, decoding of the formats
//! Crystal reads itself (PNG through `png`, JPEG and BMP in-house), the
//! EXIF-style orientation of a picture, and drawing a zoomed and turned
//! picture into the damaged part of a canvas without a scaled copy.

use crate::image::{ArgbImage, Frame, decode_png_frames};
use crate::{Canvas, LANES, Rect, bilinear_mix, over_row, scale_argb};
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
    /// The end of the source pixels read.
    end: u32,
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
                Filter::Nearest => {
                    let a = (u.floor().max(0.0) as u32).min(last);
                    Span {
                        a,
                        end: a + 1,
                        ..Span::default()
                    }
                }
                Filter::Bilinear => {
                    let c = (u - 0.5).max(0.0);
                    let a = (c.floor() as u32).min(last);
                    let b = (a + 1).min(last);
                    Span {
                        a,
                        b,
                        end: b + 1,
                        f: ((c - c.floor()) * 256.0) as u32,
                    }
                }
                Filter::Box => {
                    let lo = ((u - half).floor().max(0.0) as u32).min(last);
                    let hi = ((u + half).ceil().max(0.0) as u32).clamp(lo + 1, length);
                    Span {
                        a: lo,
                        b: hi,
                        f: 0,
                        end: hi,
                    }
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
        let opacity = self.opacity;
        let canvas_width = self.width as usize;
        let mut source = Lines::new(image, &columns, swap);
        let mut averager = BoxAverager::default();
        let mut line_pixels = Vec::new();
        let pixels = self.pixels.area(target);
        for (row, &row_span) in rows.iter().enumerate() {
            let line = (target.y as usize + row) * canvas_width + target.x as usize;
            let out = &mut pixels[line..line + target.width as usize];
            if swap {
                source.turn(&rows[row..]);
            }
            let straight =
                filter == Filter::Nearest && opacity == 255 && scale == 1.0 && !column_reversed;
            if straight {
                // Unscaled and unturned columns are neighbours in the source.
                let first = (columns[0].a - source.first) as usize;
                over_row(out, &source.line(row_span.a)[first..first + out.len()]);
                continue;
            }
            line_pixels.clear();
            match filter {
                Filter::Nearest => {
                    let from = source.line(row_span.a);
                    line_pixels.extend(columns.iter().map(|x| from[(x.a - source.first) as usize]));
                }
                Filter::Bilinear => {
                    let (upper, lower) = (source.line(row_span.a), source.line(row_span.b));
                    line_pixels.extend(columns.iter().map(|x| {
                        let (a, b) = ((x.a - source.first) as usize, (x.b - source.first) as usize);
                        if swap {
                            // The stored picture's rows are mixed first.
                            let samples = [upper[a], lower[a], upper[b], lower[b]];
                            bilinear_mix(samples, row_span.f, x.f)
                        } else {
                            bilinear_mix([upper[a], upper[b], lower[a], lower[b]], x.f, row_span.f)
                        }
                    }));
                }
                Filter::Box => averager.row(&source, row_span, &columns, &mut line_pixels),
            }
            if opacity < 255 {
                for pixel in &mut line_pixels {
                    *pixel = scale_argb(*pixel, opacity);
                }
            }
            over_row(out, &line_pixels);
        }
    }
}

/// Source rows turned at once: enough to read each source line once for
/// several rows of the target, few enough to stay in the cache.
const TURNED_ROWS: usize = 32;

/// The part of a picture's rows behind the target's columns; for a picture
/// turned a quarter, of its columns, turned into rows a few at a time.
struct Lines<'a> {
    image: &'a ArgbImage,
    /// The source range the target's columns need.
    first: u32,
    len: usize,
    swap: bool,
    turned: Vec<u32>,
    /// The source columns now in `turned`.
    turned_range: std::ops::Range<u32>,
}

impl<'a> Lines<'a> {
    fn new(image: &'a ArgbImage, columns: &[Span], swap: bool) -> Self {
        let first = columns.iter().map(|span| span.a).min().unwrap_or(0);
        let end = columns.iter().map(|span| span.end).max().unwrap_or(0);
        Self {
            image,
            first,
            len: (end - first) as usize,
            swap,
            turned: Vec::new(),
            turned_range: 0..0,
        }
    }

    /// Makes the lines of `rows[0]` available, and those of following rows
    /// that fit.
    fn turn(&mut self, rows: &[Span]) {
        let range = |span: &Span| span.a..span.end;
        let wanted = range(&rows[0]);
        if self.turned_range.start <= wanted.start && wanted.end <= self.turned_range.end {
            return;
        }
        let mut all = wanted;
        for next in rows[1..].iter().map(range) {
            let joined = all.start.min(next.start)..all.end.max(next.end);
            if joined.len() > TURNED_ROWS {
                break;
            }
            all = joined;
        }
        self.turned.resize(all.len() * self.len, 0);
        let stride = self.image.width as usize;
        for y in 0..self.len {
            let line = (self.first as usize + y) * stride;
            let from = &self.image.pixels[line + all.start as usize..line + all.end as usize];
            for (x, &pixel) in from.iter().enumerate() {
                self.turned[x * self.len + y] = pixel;
            }
        }
        self.turned_range = all;
    }

    /// Line `index` of the source from `first` on.
    fn line(&self, index: u32) -> &[u32] {
        if self.swap {
            let start = (index - self.turned_range.start) as usize * self.len;
            &self.turned[start..start + self.len]
        } else {
            let start = index as usize * self.image.width as usize + self.first as usize;
            &self.image.pixels[start..start + self.len]
        }
    }
}

/// Averages boxes of source pixels: down the lines of a target row, along
/// the sums, and then the divisions, so that the first and last vectorize.
#[derive(Default)]
struct BoxAverager {
    /// Sums of red and blue and of alpha and green, in 16-bit halves, of
    /// each source column.
    red_blue: Vec<u32>,
    alpha_green: Vec<u32>,
    /// The same of each box, with half its count added.
    box_red_blue: Vec<u32>,
    box_alpha_green: Vec<u32>,
    /// Per box, `2^24 / count` rounded up.
    multipliers: Vec<u32>,
}

impl BoxAverager {
    /// The largest box divided by multiplying. The result is exact while a
    /// sum, below 256 `count`s, times `count` does not exceed `2^24`.
    const MAX_COUNT: u32 = 256;

    fn row(&mut self, source: &Lines<'_>, lines: Span, columns: &[Span], out: &mut Vec<u32>) {
        let height = lines.b - lines.a;
        let widest = columns.iter().map(|span| span.b - span.a).max();
        if widest.is_none_or(|width| width.saturating_mul(height) > Self::MAX_COUNT) {
            out.extend(columns.iter().map(|&span| large_box(source, lines, span)));
            return;
        }
        self.sum(source, lines);
        let mut divisors = [(0, 0); Self::MAX_COUNT as usize + 1];
        for width in 1..=widest.unwrap_or(0) {
            let count = width * height;
            divisors[width as usize] = ((1u32 << 24).div_ceil(count), count / 2 * 0x0001_0001);
        }
        for boxes in [
            &mut self.box_red_blue,
            &mut self.box_alpha_green,
            &mut self.multipliers,
        ] {
            boxes.resize(columns.len(), 0);
        }
        let boxes = self.box_red_blue.iter_mut().zip(&mut self.box_alpha_green);
        for ((box_sums, box_multiplier), span) in boxes.zip(&mut self.multipliers).zip(columns) {
            let range = (span.a - source.first) as usize..(span.b - source.first) as usize;
            let (multiplier, half) = divisors[range.len()];
            let (mut red_blue, mut alpha_green) = (half, half);
            let columns = self.red_blue[range.clone()].iter();
            for (rb, ag) in columns.zip(&self.alpha_green[range]) {
                red_blue += rb;
                alpha_green += ag;
            }
            (*box_sums.0, *box_sums.1) = (red_blue, alpha_green);
            *box_multiplier = multiplier;
        }
        let sums = self.box_red_blue.iter().zip(&self.box_alpha_green);
        out.extend(sums.zip(&self.multipliers).map(|((rb, ag), multiplier)| {
            let average = |sum: u32| (sum * multiplier) >> 24;
            average(ag >> 16) << 24
                | average(rb >> 16) << 16
                | average(ag & 0xffff) << 8
                | average(rb & 0xffff)
        }));
    }

    /// Adds up each source column of `lines`.
    fn sum(&mut self, source: &Lines<'_>, lines: Span) {
        let first = source.line(lines.a);
        self.red_blue.clear();
        self.alpha_green.clear();
        self.red_blue.extend(first.iter().map(|p| p & LANES));
        self.alpha_green
            .extend(first.iter().map(|p| (p >> 8) & LANES));
        for line in lines.a + 1..lines.b {
            let sums = self.red_blue.iter_mut().zip(&mut self.alpha_green);
            for ((red_blue, alpha_green), &pixel) in sums.zip(source.line(line)) {
                *red_blue += pixel & LANES;
                *alpha_green += (pixel >> 8) & LANES;
            }
        }
    }
}

/// The average of the box `span` of `lines`. A division per channel is
/// nothing next to the pixels of a box this large.
#[cold]
fn large_box(source: &Lines<'_>, lines: Span, span: Span) -> u32 {
    let mut sums = [0u32; 4];
    for line in lines.a..lines.b {
        let line = source.line(line);
        for pixel in &line[(span.a - source.first) as usize..(span.b - source.first) as usize] {
            for (sum, channel) in sums.iter_mut().zip(pixel.to_be_bytes()) {
                *sum += u32::from(channel);
            }
        }
    }
    let count = (span.b - span.a) * (lines.b - lines.a);
    u32::from_be_bytes(sums.map(|sum| ((sum + count / 2) / count) as u8))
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

    /// Every way of drawing a picture gives the pixels worked out one by one.
    #[test]
    fn pictures_match_the_per_pixel_reference() {
        let mut seed = 3u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let picture = ArgbImage {
            width: 90,
            height: 70,
            pixels: (0..90 * 70)
                .map(|_| {
                    let alpha = [255, 255, 0, 128][next() as usize % 4];
                    crate::rgba(next(), alpha)
                })
                .collect(),
        };
        let clip = Rect {
            x: 3,
            y: 2,
            width: 50,
            height: 40,
        };
        for scale in [0.02, 0.1, 0.37, 0.5, 0.9, 1.0, 1.7, 4.0] {
            for exif in 1..=8 {
                for (x, y, opacity) in [(0.0, 0.0, 255), (-7.3, 4.6, 255), (5.0, -9.0, 90)] {
                    let placement = Placement {
                        x,
                        y,
                        scale,
                        orientation: Orientation::from_exif(exif),
                    };
                    let mut drawn = vec![0xff20_4060; 64 * 48];
                    let mut expected = drawn.clone();
                    let mut canvas = Canvas::new(&mut drawn, 64, 48);
                    canvas.set_clip(clip);
                    canvas.set_opacity(opacity);
                    canvas.draw_image(&picture, placement);
                    reference(&mut expected, 64, clip, &picture, placement, opacity);
                    assert!(drawn == expected, "{scale} EXIF {exif} {x} {y} {opacity}");
                }
            }
        }
    }

    fn reference(
        pixels: &mut [u32],
        width: u32,
        clip: Rect,
        image: &ArgbImage,
        Placement {
            x,
            y,
            scale,
            orientation,
        }: Placement,
        opacity: u8,
    ) {
        let turned = orientation.apply(image);
        let filter = if scale < 1.0 {
            Filter::Box
        } else if scale >= 3.0 || (scale == 1.0 && x.fract() == 0.0 && y.fract() == 0.0) {
            Filter::Nearest
        } else {
            Filter::Bilinear
        };
        // Work in the stored picture: a turned box may round the other way.
        let swap = orientation.swaps_axes();
        let turns = orientation.quarter_turns % 4;
        let x_reversed = orientation.mirrored ^ (turns >= 2);
        let y_reversed = turns == 1 || turns == 2;
        let (reversed_x, reversed_y) = if swap {
            (y_reversed, x_reversed)
        } else {
            (x_reversed, y_reversed)
        };
        let (right, bottom) = (
            (x + f64::from(turned.width) * scale).ceil() as i32,
            (y + f64::from(turned.height) * scale).ceil() as i32,
        );
        let at = |x: u32, y: u32| {
            let (x, y) = if swap { (y, x) } else { (x, y) };
            image.pixels[(y * image.width + x) as usize]
        };
        for py in clip.y.max(y.floor() as i32)..bottom.min(clip.y + clip.height as i32) {
            for px in clip.x.max(x.floor() as i32)..right.min(clip.x + clip.width as i32) {
                let xs = spans(filter, px, 1, x, scale, turned.width, reversed_x)[0];
                let ys = spans(filter, py, 1, y, scale, turned.height, reversed_y)[0];
                let color = match filter {
                    Filter::Nearest => at(xs.a, ys.a),
                    Filter::Bilinear => {
                        let samples = [
                            at(xs.a, ys.a),
                            at(xs.b, ys.a),
                            at(xs.a, ys.b),
                            at(xs.b, ys.b),
                        ];
                        if swap {
                            let [a, b, c, d] = samples;
                            bilinear_mix([a, c, b, d], ys.f, xs.f)
                        } else {
                            bilinear_mix(samples, xs.f, ys.f)
                        }
                    }
                    Filter::Box => {
                        let boxed: Vec<u32> = (ys.a..ys.b)
                            .flat_map(|y| (xs.a..xs.b).map(move |x| (x, y)))
                            .map(|(x, y)| at(x, y))
                            .collect();
                        let count = boxed.len() as u32;
                        [24, 16, 8, 0]
                            .map(|shift| {
                                let sum: u32 = boxed.iter().map(|p| (p >> shift) & 255).sum();
                                ((sum + count / 2) / count) << shift
                            })
                            .iter()
                            .sum()
                    }
                };
                let pixel = &mut pixels[(py as u32 * width + px as u32) as usize];
                *pixel = crate::over(scale_argb(color, opacity), *pixel);
            }
        }
    }

    #[test]
    fn box_division_is_exact() {
        for count in 1..=BoxAverager::MAX_COUNT {
            let multiplier = (1u32 << 24).div_ceil(count);
            for sum in 0..=255 * count {
                let rounded = sum + count / 2;
                assert_eq!((rounded * multiplier) >> 24, rounded / count);
            }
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
}

#[cfg(test)]
mod cover_tests {
    use super::*;

    #[test]
    fn large_pictures_shrink_to_cover_the_screen() {
        let small_png = crate::encode_png(2, 1, &[0xffff0000, 0x80000080]).unwrap();
        let picture = decode_picture(&small_png, 16).unwrap();
        assert_eq!(picture.image().pixels, [0xffff0000, 0x80000080]);
        assert!(!picture.is_animated());
        assert!(decode_picture(&small_png, 1).is_err());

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
