//! Reading a picture file into premultiplied ARGB.
//!
//! Every format Opal opens is decoded in-house by `crystal-image`.

use crystal_image::{ArgbImage, Orientation, Picture, PictureFormat};
use std::io::{self, Read};
use std::path::Path;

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

/// Whether `path` looks like a picture Opal reads, by extension.
pub fn is_picture_path(path: &Path) -> bool {
    PictureFormat::has_extension(path, PictureFormat::OPAL_EXTENSIONS)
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
    let format = PictureFormat::sniff(data, extension)
        .ok_or_else(|| unsupported("This is not a picture Opal can read."))?;
    let mut vector_size = None;
    let mut reduced = 1;
    let mut full_size = None;
    let picture = match format {
        PictureFormat::Jpeg if area.is_some() => {
            let size = crystal_image::jpeg_size(data);
            reduced = match (size, area) {
                (Some(size), Some(area)) => reduction_for(size, area),
                _ => 1,
            };
            full_size = size;
            let jpeg = crystal_image::decode_jpeg_reduced(data, MAX_PIXELS, reduced)?;
            Picture::still(jpeg.image, Orientation::from_exif(jpeg.orientation))
        }
        PictureFormat::Svg => {
            let (image, size) = decode_svg(data)?;
            vector_size = Some(size);
            upright(image)
        }
        _ => crystal_image::decode_picture(data, MAX_PIXELS)?,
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

fn decode_svg(data: &[u8]) -> io::Result<(ArgbImage, (f32, f32))> {
    let mut own = (0.0, 0.0);
    let image = crystal_image::decode_svg(
        data,
        |size| {
            own = size;
            let longest = size.0.max(size.1).max(1.0);
            longest.clamp(SVG_MIN_SIDE, SVG_MAX_SIDE) / longest
        },
        MAX_PIXELS,
    )?;
    Ok((image, own))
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
    fn malformed_headers_return_errors_without_panicking() {
        let error = decode_bytes(b"plain text", Some("png"), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(is_picture_path(Path::new("/a/B.JPG")));
        assert!(!is_picture_path(Path::new("/a/notes.txt")));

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
