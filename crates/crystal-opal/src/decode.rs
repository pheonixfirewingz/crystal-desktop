//! Reading a picture file into premultiplied ARGB.
//!
//! PNG, JPEG, and BMP go through `crystal-renderer` (JPEG and BMP are
//! Crystal's own decoders). WebP, JPEG XL, and SVG use registry crates
//! that only Opal may depend on: `image-webp`, `jxl-oxide` (single
//! threaded, no thread pool left behind), and `resvg` (no embedded raster
//! images, so an SVG cannot make Opal read other files).

use crystal_renderer::{ArgbImage, Frame, Orientation, Picture, PictureFormat, frame_delay};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Largest picture decoded, in pixels: 64 MP is 256 MiB as ARGB.
pub const MAX_PIXELS: usize = 64 * 1024 * 1024;
/// Largest file read.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// An SVG is drawn so its longer side is at least this many pixels (and
/// at most [`SVG_MAX_SIDE`]), so it stays sharp when shown large.
const SVG_MIN_SIDE: f32 = 2048.0;
const SVG_MAX_SIDE: f32 = 4096.0;

/// A decoded picture and what it was.
#[derive(Debug)]
pub struct Decoded {
    pub picture: Picture,
    pub format: PictureFormat,
    /// For SVG, its own size in CSS pixels (the raster is larger).
    pub vector_size: Option<(f32, f32)>,
    /// A large JPEG decoded at 1/`reduced` of its size on each side (see
    /// [`reduction_for`]); 1 for a full-size picture.
    pub reduced: u32,
    /// The picture's own width and height (before turning), whatever
    /// size it was decoded at.
    pub full_size: (u32, u32),
}

/// The DCT reduction (1, 2, 4 or 8) for a `width`×`height` JPEG shown in a
/// physical `area`: the largest at which fitting the picture still shrinks
/// it to half or less, so a window up to twice as large still shows real
/// pixels. Zooming in past them loads the full picture.
pub fn reduction_for((width, height): (u32, u32), (area_w, area_h): (u32, u32)) -> u32 {
    let shrinks_enough = |d: u32| {
        let (w, h) = (width.div_ceil(d), height.div_ceil(d));
        // fit = min(area_w / w, area_h / h) <= 1/2
        u64::from(area_w) * 2 <= u64::from(w) || u64::from(area_h) * 2 <= u64::from(h)
    };
    [8, 4, 2]
        .into_iter()
        .find(|&d| shrinks_enough(d))
        .unwrap_or(1)
}

fn unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// Whether `path` looks like a picture Opal reads, by extension.
pub fn is_picture_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            PictureFormat::EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

/// Reads and decodes `path`. With `area` (the physical size it is shown
/// in), a large JPEG is decoded reduced (see [`reduction_for`]).
pub fn decode_file(path: &Path, area: Option<(u32, u32)>) -> io::Result<Decoded> {
    // A FIFO or device named like a picture would block the decode
    // worker forever; only regular files are read.
    let file = crystal_sys::fs::open_regular(path).map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidInput {
            unsupported("This is not a picture file.")
        } else {
            error
        }
    })?;
    if file.metadata()?.len() > MAX_FILE_BYTES {
        return Err(unsupported("The file is larger than 256 MB."));
    }
    let mut data = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err(unsupported("The file is larger than 256 MB."));
    }
    let extension = path.extension().and_then(|ext| ext.to_str());
    decode_bytes(&data, extension, area)
}

pub fn decode_bytes(
    data: &[u8],
    extension: Option<&str>,
    area: Option<(u32, u32)>,
) -> io::Result<Decoded> {
    let head = &data[..data.len().min(512)];
    let format = PictureFormat::sniff(head, extension)
        .ok_or_else(|| unsupported("This is not a picture Opal can read."))?;
    let mut vector_size = None;
    let mut reduced = 1;
    let mut full_size = None;
    let picture = match format {
        PictureFormat::Jpeg if area.is_some() => {
            let size = crystal_renderer::jpeg_size(data);
            reduced = match (size, area) {
                (Some(size), Some(area)) => reduction_for(size, area),
                _ => 1,
            };
            full_size = size;
            let jpeg = crystal_renderer::decode_jpeg_reduced(data, MAX_PIXELS, reduced)?;
            Picture::still(jpeg.image, Orientation::from_exif(jpeg.orientation))
        }
        PictureFormat::Png | PictureFormat::Jpeg | PictureFormat::Bmp => {
            crystal_renderer::decode_picture(data, MAX_PIXELS)?
        }
        PictureFormat::WebP => animation(decode_webp(data)?),
        PictureFormat::JpegXl => animation(decode_jxl(data)?),
        PictureFormat::Svg => {
            let (image, size) = decode_svg(data)?;
            vector_size = Some(size);
            upright(image)
        }
    };
    let full_size = full_size
        .filter(|_| reduced > 1)
        .or_else(|| {
            let frame = picture.frames.first()?;
            Some((frame.image.width, frame.image.height))
        })
        .unwrap_or_default();
    Ok(Decoded {
        picture,
        format,
        vector_size,
        reduced,
        full_size,
    })
}

fn upright(image: ArgbImage) -> Picture {
    Picture::still(image, Orientation::UPRIGHT)
}

fn animation((frames, loops): (Vec<Frame>, u32)) -> Picture {
    Picture {
        frames,
        loops,
        orientation: Orientation::UPRIGHT,
    }
}

/// Whether one more `width`×`height` frame fits Opal's pixel budget after
/// `frames` (all frames of an animation together share [`MAX_PIXELS`]).
fn frame_fits(frames: &[Frame], pixels: usize) -> bool {
    frames.len().saturating_add(1).saturating_mul(pixels) <= MAX_PIXELS
}

fn check_size(width: u32, height: u32) -> io::Result<usize> {
    let pixels = (width as usize).saturating_mul(height as usize);
    if pixels == 0 {
        return Err(invalid("The picture has no pixels."));
    }
    if pixels > MAX_PIXELS {
        return Err(unsupported(format!(
            "The picture is {width} × {height}, larger than Opal's 64 megapixel limit."
        )));
    }
    Ok(pixels)
}

/// Straight-alpha 8-bit samples to premultiplied ARGB.
fn premultiplied(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let a32 = u32::from(a);
    let scale = |c: u8| (u32::from(c) * a32 + 127) / 255;
    a32 << 24 | scale(r) << 16 | scale(g) << 8 | scale(b)
}

fn opaque(r: u8, g: u8, b: u8) -> u32 {
    0xff00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

/// A WebP picture, or every frame of an animated one (composited by the
/// decoder) and its loop count (0: forever).
fn decode_webp(data: &[u8]) -> io::Result<(Vec<Frame>, u32)> {
    let mut decoder = image_webp::WebPDecoder::new(io::Cursor::new(data)).map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    let pixels = check_size(width, height)?;
    decoder.set_memory_limit(MAX_PIXELS * 4);
    let size = decoder
        .output_buffer_size()
        .ok_or_else(|| invalid("The WebP picture is too large."))?;
    let alpha = decoder.has_alpha();
    let bpp = if alpha { 4 } else { 3 };
    let expected = pixels
        .checked_mul(bpp)
        .ok_or_else(|| invalid("The WebP picture is too large."))?;
    if size != expected {
        return Err(invalid("The WebP picture size does not match its buffer."));
    }
    let convert = |bytes: &[u8]| -> ArgbImage {
        let pixels = if alpha {
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| premultiplied(p[0], p[1], p[2], p[3]))
                .collect()
        } else {
            bytes
                .as_chunks::<3>()
                .0
                .iter()
                .map(|p| opaque(p[0], p[1], p[2]))
                .collect()
        };
        ArgbImage {
            width,
            height,
            pixels,
        }
    };
    let mut bytes = vec![0u8; size];
    if !decoder.is_animated() {
        decoder.read_image(&mut bytes).map_err(invalid)?;
        return Ok((
            vec![Frame {
                image: convert(&bytes),
                delay: std::time::Duration::ZERO,
            }],
            0,
        ));
    }
    let loops = match decoder.loop_count() {
        image_webp::LoopCount::Forever => 0,
        image_webp::LoopCount::Times(times) => u32::from(times.get()),
    };
    let mut frames = Vec::new();
    while frames.len() < decoder.num_frames() as usize {
        if !frame_fits(&frames, pixels) {
            // Too long to keep in memory: the first frame alone.
            frames.truncate(1);
            return Ok((frames, 0));
        }
        match decoder.read_frame(&mut bytes) {
            Ok(milliseconds) => frames.push(Frame {
                image: convert(&bytes),
                delay: frame_delay(u64::from(milliseconds)),
            }),
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(invalid(error)),
        }
    }
    if frames.is_empty() {
        return Err(invalid("The WebP animation has no frames."));
    }
    Ok((frames, loops))
}

/// A JPEG XL picture, or every keyframe of an animated one and its loop
/// count (0: forever).
fn decode_jxl(data: &[u8]) -> io::Result<(Vec<Frame>, u32)> {
    use jxl_oxide::{AllocTracker, EnumColourEncoding, JxlImage, PixelFormat, RenderingIntent};
    let mut image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(MAX_PIXELS * 16))
        .read(io::Cursor::new(data))
        .map_err(invalid)?;
    let (width, height) = (image.width(), image.height());
    let pixels = check_size(width, height)?;
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let format = image.pixel_format();
    // (ticks per second numerator, denominator, loops)
    let animation = image
        .image_header()
        .metadata
        .animation
        .as_ref()
        .map(|header| {
            (
                header.tps_numerator,
                header.tps_denominator,
                header.num_loops,
            )
        });
    let keyframes = if animation.is_some() {
        image.num_loaded_keyframes().max(1)
    } else {
        1
    };
    let mut frames = Vec::new();
    let mut bytes = Vec::new();
    for index in 0..keyframes {
        if !frame_fits(&frames, pixels) {
            frames.truncate(1);
            return Ok((frames, 0));
        }
        let render = match image.render_frame(index) {
            Ok(render) => render,
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(invalid(error)),
        };
        let mut stream = render.stream();
        let channels = stream.channels() as usize;
        if stream.width() != width || stream.height() != height {
            return Err(invalid(
                "The JPEG XL frame size does not match the picture.",
            ));
        }
        let supported = matches!(
            (format, channels),
            (PixelFormat::Gray, 1)
                | (PixelFormat::Graya, 2)
                | (PixelFormat::Rgb, 3)
                | (PixelFormat::Rgba, 4)
        );
        if !supported {
            return Err(unsupported("CMYK JPEG XL pictures are not supported."));
        }
        let needed = pixels
            .checked_mul(channels)
            .ok_or_else(|| invalid("The JPEG XL picture is too large."))?;
        bytes.resize(needed, 0);
        stream.write_to_buffer::<u8>(&mut bytes);
        let out: Vec<u32> = match (format, channels) {
            (PixelFormat::Gray, 1) => bytes.iter().map(|&g| opaque(g, g, g)).collect(),
            (PixelFormat::Graya, 2) => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| premultiplied(p[0], p[0], p[0], p[1]))
                .collect(),
            (PixelFormat::Rgb, 3) => bytes
                .as_chunks::<3>()
                .0
                .iter()
                .map(|p| opaque(p[0], p[1], p[2]))
                .collect(),
            (PixelFormat::Rgba, 4) => bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| premultiplied(p[0], p[1], p[2], p[3]))
                .collect(),
            _ => unreachable!("validated supported format and channel count above"),
        };
        // Ticks per second come from the animation header.
        let milliseconds = animation.map_or(0, |(numerator, denominator, _)| {
            let ticks = u128::from(render.duration()) * 1000 * u128::from(denominator);
            u64::try_from(ticks / u128::from(numerator.max(1))).unwrap_or(u64::MAX)
        });
        frames.push(Frame {
            image: ArgbImage {
                width,
                height,
                pixels: out,
            },
            delay: if keyframes > 1 {
                frame_delay(milliseconds)
            } else {
                std::time::Duration::ZERO
            },
        });
    }
    if frames.is_empty() {
        return Err(invalid("The JPEG XL picture has no frames."));
    }
    let loops = animation.map_or(0, |(_, _, loops)| loops);
    Ok((frames, loops))
}

/// The system fonts, read once, the first time an SVG has text.
fn fonts() -> Arc<resvg::usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut database = resvg::usvg::fontdb::Database::new();
            database.load_system_fonts();
            // fontdb's generic families default to Windows fonts; point
            // them at fonts a Linux system has.
            let pick = |names: &[&str]| -> Option<String> {
                names
                    .iter()
                    .find(|name| {
                        database
                            .faces()
                            .any(|face| face.families.iter().any(|(family, _)| family == *name))
                    })
                    .map(|name| (*name).to_owned())
            };
            let sans = pick(&["DejaVu Sans", "Noto Sans", "Liberation Sans", "Cantarell"]);
            let serif = pick(&["DejaVu Serif", "Noto Serif", "Liberation Serif"]);
            let mono = pick(&["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono"]);
            if let Some(sans) = &sans {
                database.set_sans_serif_family(sans.clone());
            }
            if let Some(serif) = serif.as_ref().or(sans.as_ref()) {
                database.set_serif_family(serif.clone());
            }
            if let Some(mono) = mono {
                database.set_monospace_family(mono);
            }
            Arc::new(database)
        })
        .clone()
}

fn decode_svg(data: &[u8]) -> io::Result<(ArgbImage, (f32, f32))> {
    use resvg::{tiny_skia, usvg};
    // usvg's default resolver reads any path an `<image href>` names,
    // absolute ones too, whatever `resources_dir` says. Refuse them all:
    // an SVG must not make Opal read other files (or a FIFO, or
    // `/dev/zero`). Embedded `data:` images still resolve.
    let mut options = usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    };
    // Only pay for the font scan when the drawing has text (or is gzipped,
    // where `<text` is hidden behind compression).
    if data.starts_with(&[0x1f, 0x8b]) || data.windows(5).any(|w| w == b"<text") {
        options.fontdb = fonts();
        // Text without a font-family gets the serif face, as in browsers.
        options.font_family = "serif".into();
    }
    let tree = usvg::Tree::from_data(data, &options).map_err(invalid)?;
    let size = tree.size();
    let (svg_width, svg_height) = (size.width(), size.height());
    if !svg_width.is_finite() || !svg_height.is_finite() || svg_width <= 0.0 || svg_height <= 0.0 {
        return Err(invalid("The SVG picture has no area."));
    }
    let longest = svg_width.max(svg_height).max(1.0);
    let factor = longest.clamp(SVG_MIN_SIDE, SVG_MAX_SIDE) / longest;
    let width = (svg_width * factor).round().max(1.0) as u32;
    let height = (svg_height * factor).round().max(1.0) as u32;
    check_size(width, height)?;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| invalid("The SVG picture has no area."))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(factor, factor),
        &mut pixmap.as_mut(),
    );
    // tiny-skia pixels are premultiplied RGBA.
    let pixels = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            u32::from(p[3]) << 24 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2])
        })
        .collect();
    Ok((
        ArgbImage {
            width,
            height,
            pixels,
        },
        (svg_width, svg_height),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_an_svg_sharp_and_premultiplied() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <rect width="10" height="10" fill="#ff0000"/>
            <rect x="10" width="10" height="10" fill="#0000ff" fill-opacity="0.5"/>
        </svg>"##;
        let decoded = decode_bytes(svg, Some("svg"), None).unwrap();
        assert_eq!(decoded.format, PictureFormat::Svg);
        assert_eq!(decoded.vector_size, Some((20.0, 10.0)));
        let image = decoded.picture.image();
        assert_eq!((image.width, image.height), (2048, 1024));
        assert_eq!(image.pixels[0], 0xffff_0000);
        let right = image.pixels[(image.width - 1) as usize];
        assert_eq!(right >> 24, 0x80);
        assert_eq!(right & 0xff, 0x80);
    }

    #[test]
    fn refuses_what_is_not_a_picture() {
        let error = decode_bytes(b"plain text", Some("png"), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(is_picture_path(Path::new("/a/B.JPG")));
        assert!(!is_picture_path(Path::new("/a/notes.txt")));
    }

    #[test]
    fn malformed_headers_return_errors_without_panicking() {
        let cases: &[(&[u8], Option<&str>)] = &[
            (b"", None),
            (b"\x89PNG\r\n\x1a\n", Some("png")),
            (b"\xff\xd8\xff\xe0\x00", Some("jpg")),
            (b"BM\x00\x00\x00\x00", Some("bmp")),
            (b"RIFF\x00\x00\x00\x00WEBP", Some("webp")),
            (
                b"RIFF\x10\x00\x00\x00WEBPVP8 \x00\x00\x00\x00",
                Some("webp"),
            ),
            (b"\xff\x0a\x00\x00\x00", Some("jxl")),
            (b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a\x00\x00", Some("jxl")),
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\"/>",
                Some("svg"),
            ),
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"-5\" height=\"10\"/>",
                Some("svg"),
            ),
            (b"<svg><unclosed", Some("svg")),
            (b"\x1f\x8b\x08\x00corrupt", Some("svgz")),
        ];
        for (bytes, ext) in cases {
            assert!(
                decode_bytes(bytes, *ext, None).is_err(),
                "expected error for {ext:?} ({} bytes)",
                bytes.len()
            );
        }
    }

    #[test]
    fn an_svg_cannot_load_another_file() {
        let dir = std::env::temp_dir().join(format!("crystal-opal-href-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let inner = dir.join("inner.svg");
        std::fs::write(
            &inner,
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##,
        )
        .unwrap();
        let outer = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image href="{}" width="10" height="10"/></svg>"#,
            inner.display()
        );
        let decoded = decode_bytes(outer.as_bytes(), Some("svg"), None).unwrap();
        assert!(decoded.picture.image().pixels.iter().all(|&p| p == 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_a_fifo_named_like_a_picture() {
        let dir = std::env::temp_dir().join(format!("crystal-opal-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("trap.png");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if made.is_ok_and(|status| status.success()) {
            let error = decode_file(&fifo, None).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reduces_only_pictures_much_larger_than_the_area() {
        let area = (1920, 1080);
        assert_eq!(reduction_for((4000, 3000), area), 1);
        assert_eq!(reduction_for((8192, 6144), area), 2);
        assert_eq!(reduction_for((16384, 12288), area), 4);
        assert_eq!(reduction_for((65535, 1000), area), 8);
        assert_eq!(reduction_for((100, 100), area), 1);
    }
}
