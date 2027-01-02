//! Recognising picture files, decoding any of them, and the EXIF-style
//! orientation of a picture.

use crate::{ArgbImage, Frame};
use std::io;
use std::path::Path;

/// A picture file format, recognised by its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    Png,
    Jpeg,
    Bmp,
    WebP,
    Gif,
    Qoi,
    Tiff,
    /// A Windows icon or cursor.
    Ico,
    /// PBM, PGM, PPM, or PAM.
    Netpbm,
    JpegXl,
    Svg,
}

impl PictureFormat {
    /// The format of a file starting with `head` (its first 512 bytes or
    /// fewer; for SVG, whose element may stand far down, as many as there
    /// are). Gzip data is SVG (SVGZ) if it holds one, or `extension` says
    /// so.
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
        if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
            return Some(Self::Gif);
        }
        if head.starts_with(b"qoif") {
            return Some(Self::Qoi);
        }
        if crate::tiff::is_tiff(head) {
            return Some(Self::Tiff);
        }
        if crate::ico::is_icon(head) {
            return Some(Self::Ico);
        }
        if crate::netpbm::is_netpbm(head) {
            return Some(Self::Netpbm);
        }
        if head.starts_with(&[0xff, 0x0a])
            || head.starts_with(&[
                0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
            ])
        {
            return Some(Self::JpegXl);
        }
        let is_svgz = extension.is_some_and(|name| name.eq_ignore_ascii_case("svgz"));
        if head.starts_with(&[0x1f, 0x8b]) && is_svgz || crate::svg::looks_like_svg(head) {
            return Some(Self::Svg);
        }
        None
    }

    /// File extensions (lower case) that usually hold a picture
    /// [`decode_picture`] reads.
    pub const EXTENSIONS: &'static [&'static str] = &[
        "png", "apng", "jpg", "jpeg", "jpe", "jfif", "bmp", "dib", "webp", "gif", "qoi", "tif",
        "tiff", "ico", "cur", "pbm", "pgm", "ppm", "pnm", "pam", "svg", "svgz", "jxl",
    ];

    /// Every file Opal opens.
    pub const OPAL_EXTENSIONS: &'static [&'static str] = Self::EXTENSIONS;

    /// Whether `path` ends in one of `extensions`, whatever its case.
    pub fn has_extension(path: &Path, extensions: &[&str]) -> bool {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extensions
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(extension))
            })
    }

    /// The usual extension for this format, if [`decode_picture`] reads it.
    pub fn extension(self) -> Option<&'static str> {
        match self {
            Self::Png => Some("png"),
            Self::Jpeg => Some("jpg"),
            Self::Bmp => Some("bmp"),
            Self::WebP => Some("webp"),
            Self::Gif => Some("gif"),
            Self::Qoi => Some("qoi"),
            Self::Tiff => Some("tiff"),
            Self::Ico => Some("ico"),
            Self::Netpbm => Some("pnm"),
            Self::Svg => Some("svg"),
            Self::JpegXl => Some("jxl"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Bmp => "BMP",
            Self::WebP => "WebP",
            Self::Gif => "GIF",
            Self::Qoi => "QOI",
            Self::Tiff => "TIFF",
            Self::Ico => "Icon",
            Self::Netpbm => "Netpbm",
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

/// Decodes the picture file held in `data`, animations too, refusing
/// pictures of more than `max_pixels`. A drawing (SVG) comes out at its own
/// size, or as large as `max_pixels` lets it; [`crate::decode_svg`] draws
/// it at any other.
pub fn decode_picture(data: &[u8], max_pixels: usize) -> io::Result<Picture> {
    decode(data, max_pixels, false)
}

/// [`decode_picture`], stopping after an animation's first frame if
/// `first_only`.
fn decode(data: &[u8], max_pixels: usize, first_only: bool) -> io::Result<Picture> {
    let mut orientation = Orientation::UPRIGHT;
    let (mut frames, mut loops) = match sniff(data) {
        Some(PictureFormat::Png) => crate::png::decode(data, max_pixels, first_only)?,
        Some(PictureFormat::WebP) => {
            orientation = Orientation::from_exif(crate::webp::orientation(data));
            crate::webp::decode(data, max_pixels, first_only)?
        }
        Some(PictureFormat::Gif) => crate::gif::decode(data, max_pixels, first_only)?,
        Some(PictureFormat::Jpeg) => {
            let jpeg = crate::jpeg::decode_jpeg(data, max_pixels)?;
            return Ok(Picture::still(
                jpeg.image,
                Orientation::from_exif(jpeg.orientation),
            ));
        }
        Some(PictureFormat::Bmp) => {
            let image = crate::bmp::decode_bmp(data, max_pixels)?;
            return Ok(Picture::still(image, Orientation::UPRIGHT));
        }
        Some(PictureFormat::Qoi) => {
            let image = crate::qoi::decode(data, max_pixels)?;
            return Ok(Picture::still(image, Orientation::UPRIGHT));
        }
        Some(PictureFormat::Tiff) => {
            let (image, orientation) = crate::tiff::decode(data, max_pixels)?;
            return Ok(Picture::still(image, Orientation::from_exif(orientation)));
        }
        Some(PictureFormat::Ico) => {
            let image = crate::ico::decode(data, max_pixels)?;
            return Ok(Picture::still(image, Orientation::UPRIGHT));
        }
        Some(PictureFormat::Netpbm) => {
            let image = crate::netpbm::decode(data, max_pixels)?;
            return Ok(Picture::still(image, Orientation::UPRIGHT));
        }
        Some(PictureFormat::Svg) => {
            let fit = |size| within(size, max_pixels);
            let image = crate::svg::decode_svg(data, |size| fit(size).min(1.0), max_pixels)?;
            return Ok(Picture::still(image, Orientation::UPRIGHT));
        }
        Some(PictureFormat::JpegXl) => {
            let (frames, loops, turned) = crate::jxl::decode(data, max_pixels, first_only)?;
            orientation = Orientation::from_exif(turned);
            (frames, loops)
        }
        None => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "not a picture format Crystal reads",
            ));
        }
    };
    if let [only] = frames.as_mut_slice() {
        // Nothing to play.
        only.delay = std::time::Duration::ZERO;
        loops = 0;
    }
    Ok(Picture {
        frames,
        loops,
        orientation,
    })
}

/// How many times its size a drawing can be for `max_pixels` to hold it.
fn within((width, height): (f32, f32), max_pixels: usize) -> f32 {
    // A little less, for sides rounded up.
    let pixels = f64::from(width) * f64::from(height);
    ((max_pixels as f64 / pixels).sqrt() * 0.999) as f32
}

fn sniff(data: &[u8]) -> Option<PictureFormat> {
    PictureFormat::sniff(data, None)
}

/// Decodes the picture file held in `data`, shrunk by a whole
/// factor (box-averaged) to the smallest size that still covers
/// `cover_width`×`cover_height`, and to at most `max_pixels`. Its first
/// frame is taken and its orientation applied. Plain PNGs are shrunk row by
/// row as they decode, so even very large ones never need more than the
/// result, and drawings (SVG) are drawn just as large as they are needed;
/// other pictures are decoded whole first, which is refused past
/// `max_source_pixels`. For wallpapers, which are drawn at screen size.
pub fn decode_picture_to_cover(
    data: &[u8],
    cover_width: u32,
    cover_height: u32,
    max_pixels: usize,
    max_source_pixels: usize,
) -> io::Result<ArgbImage> {
    let (cover_width, cover_height) = (cover_width.max(1), cover_height.max(1));
    if sniff(data) == Some(PictureFormat::Png)
        && let Some(image) = streamed_png(data, cover_width, cover_height, max_pixels)?
    {
        return Ok(image);
    }
    if sniff(data) == Some(PictureFormat::Svg) {
        let cover = |(width, height): (f32, f32)| {
            let cover = (cover_width as f32 / width).max(cover_height as f32 / height);
            cover.min(within((width, height), max_pixels))
        };
        return crate::svg::decode_svg(data, cover, max_pixels);
    }
    let mut picture = match jpeg_reduction(data, cover_width, cover_height) {
        // DCT scaling: a JPEG comes out of the decoder already shrunk.
        Some(reduce) => {
            let jpeg = crate::jpeg::decode_jpeg_reduced(data, max_source_pixels, reduce)?;
            Picture::still(jpeg.image, Orientation::from_exif(jpeg.orientation))
        }
        None => decode(data, max_source_pixels, true)?,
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
    if sniff(data) != Some(PictureFormat::Jpeg) {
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

/// The width and height the picture file in `data` declares,
/// before any orientation, without decoding it.
pub fn picture_size(data: &[u8]) -> Option<(u32, u32)> {
    let be = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let size = match sniff(data)? {
        PictureFormat::Png if data.get(12..16) == Some(b"IHDR") => (be(16)?, be(20)?),
        PictureFormat::Jpeg => crate::jpeg::jpeg_size(data)?,
        PictureFormat::Bmp => crate::bmp::size(data)?,
        PictureFormat::WebP => crate::webp::size(data)?,
        PictureFormat::Gif => crate::gif::size(data)?,
        PictureFormat::Qoi => crate::qoi::size(data)?,
        PictureFormat::Tiff => crate::tiff::size(data)?,
        PictureFormat::Ico => crate::ico::size(data)?,
        PictureFormat::JpegXl => crate::jxl::size(data)?,
        PictureFormat::Netpbm => crate::netpbm::size(data)?,
        PictureFormat::Svg => {
            let (width, height) = crate::svg::svg_size(data)?;
            (
                width.round().max(1.0) as u32,
                height.round().max(1.0) as u32,
            )
        }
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
    let png = crate::png::Png::parse(data)?;
    if png.needs_all() {
        return Ok(None);
    }
    let factor = shrink_factor(png.width, png.height, cover_width, cover_height, max_pixels)?;
    let (out_width, out_height) = (png.width / factor, png.height / factor);
    let mut rows = png.rows()?;
    let mut row = vec![0; png.width as usize];
    let mut shrunk = BoxShrink::new(png.width, factor);
    let mut pixels = Vec::with_capacity(out_width as usize * out_height as usize);
    for _ in 0..out_height * factor {
        png.next_row(&mut rows, &mut row)?;
        shrunk.add_row(&row, &mut pixels);
    }
    Ok(Some(ArgbImage {
        width: out_width,
        height: out_height,
        pixels,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
