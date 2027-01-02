//! Expected pictures, comparisons, and small file-building helpers.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use crystal_image::{ArgbImage, Picture, decode_picture};

/// More pixels than any picture in these tests has.
pub const MAX_PIXELS: usize = 1 << 22;

/// A picture as the specifications describe it: 8-bit RGBA, not premultiplied.
#[derive(Clone)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

impl Rgba {
    pub fn new(width: u32, height: u32, pixels: Vec<[u8; 4]>) -> Self {
        assert_eq!(pixels.len(), (width * height) as usize);
        Self {
            width,
            height,
            pixels,
        }
    }

    pub fn from_fn(width: u32, height: u32, mut pixel: impl FnMut(u32, u32) -> [u8; 4]) -> Self {
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        Self::new(width, height, pixels.map(|(x, y)| pixel(x, y)).collect())
    }

    pub fn filled(width: u32, height: u32, pixel: [u8; 4]) -> Self {
        Self::from_fn(width, height, |_, _| pixel)
    }

    pub fn transparent(width: u32, height: u32) -> Self {
        Self::filled(width, height, [0; 4])
    }

    pub fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.pixels[(y * self.width + x) as usize]
    }

    /// Draws `other` with its top left corner at `(left, top)`, replacing.
    pub fn put(&mut self, left: u32, top: u32, other: &Rgba) {
        for y in 0..other.height {
            for x in 0..other.width {
                self.pixels[((top + y) * self.width + left + x) as usize] = other.at(x, y);
            }
        }
    }
}

/// Crystal's pixel format: premultiplied 0xAARRGGBB, each channel
/// `round(c * a / 255)`. Fully transparent pixels are 0.
pub fn premultiply([r, g, b, a]: [u8; 4]) -> u32 {
    let scale = |c: u8| (2 * u32::from(c) * u32::from(a) + 255) / 510;
    u32::from(a) << 24 | scale(r) << 16 | scale(g) << 8 | scale(b)
}

/// 0xAARRGGBB, not premultiplied, as VP8L packs a pixel.
pub fn argb([r, g, b, a]: [u8; 4]) -> u32 {
    u32::from_be_bytes([a, r, g, b])
}

pub fn from_argb(pixel: u32) -> [u8; 4] {
    let [a, r, g, b] = pixel.to_be_bytes();
    [r, g, b, a]
}

pub fn data(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Reads an expected picture. This uses the `png` crate directly, so the
/// expectation does not pass through the crate under test.
pub fn expected(name: &str) -> Rgba {
    let bytes = data(name);
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buffer).unwrap();
    let samples = &buffer[..info.buffer_size()];
    let pixels = match info.color_type {
        png::ColorType::Rgb => samples
            .chunks_exact(3)
            .map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Rgba => samples
            .chunks_exact(4)
            .map(|p| [p[0], p[1], p[2], p[3]])
            .collect(),
        png::ColorType::Grayscale => samples.iter().map(|&v| [v, v, v, 255]).collect(),
        other => panic!("{name}: unexpected fixture colour type {other:?}"),
    };
    Rgba::new(info.width, info.height, pixels)
}

pub fn decode(name: &str, bytes: &[u8]) -> Picture {
    decode_picture(bytes, MAX_PIXELS)
        .unwrap_or_else(|error| panic!("{name}: valid file refused: {error}"))
}

/// Compares every pixel, allowing each premultiplied channel to be off by
/// `tolerance`. The panic message shows the first few differences.
#[track_caller]
pub fn assert_image(name: &str, got: &ArgbImage, want: &Rgba, tolerance: u8) {
    assert_eq!(
        (got.width, got.height),
        (want.width, want.height),
        "{name}: size"
    );
    assert_eq!(
        got.pixels.len(),
        want.pixels.len(),
        "{name}: number of pixels"
    );
    let mut wrong = 0;
    let mut worst = 0;
    let mut report = String::new();
    for (at, (&g, &w)) in got.pixels.iter().zip(&want.pixels).enumerate() {
        let w = premultiply(w);
        let off = g
            .to_be_bytes()
            .iter()
            .zip(w.to_be_bytes())
            .map(|(&a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        worst = worst.max(off);
        if off > tolerance {
            wrong += 1;
            if wrong <= 6 {
                let (x, y) = (at as u32 % want.width, at as u32 / want.width);
                write!(report, "\n  at ({x}, {y}): expected {w:08x}, got {g:08x}").unwrap();
            }
        }
    }
    let total = want.pixels.len();
    assert!(
        wrong == 0,
        "{name}: {wrong} of {total} pixels differ by more than {tolerance} (worst {worst}){report}"
    );
}

/// Writes a stream built in a test, with its expected frames, for
/// `tests/data/crosscheck.py` to decode with Pillow.
fn dump(name: &str, bytes: &[u8], frames: &[(&Rgba, u64)]) {
    let Some(directory) = std::env::var_os("CRYSTAL_IMAGE_SPEC_DUMP").map(PathBuf::from) else {
        return;
    };
    let mut expected = Vec::new();
    for (frame, delay) in frames {
        expected.extend(frame.width.to_le_bytes());
        expected.extend(frame.height.to_le_bytes());
        expected.extend(delay.to_le_bytes());
        expected.extend(frame.pixels.iter().flatten());
    }
    let name = name.replace([' ', '/'], "_");
    std::fs::write(directory.join(format!("{name}.file")), bytes).unwrap();
    std::fs::write(directory.join(format!("{name}.expected")), expected).unwrap();
}

/// A still picture: exactly one frame, no delay, no loops, exact pixels.
#[track_caller]
pub fn check_still(name: &str, bytes: &[u8], want: &Rgba) {
    check_still_within(name, bytes, want, 0);
}

#[track_caller]
pub fn check_still_within(name: &str, bytes: &[u8], want: &Rgba, tolerance: u8) {
    dump(name, bytes, &[(want, 0)]);
    let picture = decode(name, bytes);
    assert_eq!(picture.frames.len(), 1, "{name}: number of frames");
    assert!(
        !picture.is_animated(),
        "{name}: a still picture is not animated"
    );
    assert_eq!(
        picture.frames[0].delay,
        Duration::ZERO,
        "{name}: delay of a still picture"
    );
    assert_eq!(picture.loops, 0, "{name}: loops of a still picture");
    assert_image(name, picture.image(), want, tolerance);
}

/// An animation: every composited frame, its delay in milliseconds, and how
/// often it plays.
#[track_caller]
pub fn check_animation(name: &str, bytes: &[u8], loops: u32, want: &[(Rgba, u64)]) {
    let frames: Vec<_> = want.iter().map(|(frame, delay)| (frame, *delay)).collect();
    dump(name, bytes, &frames);
    let picture = decode(name, bytes);
    assert_eq!(picture.frames.len(), want.len(), "{name}: number of frames");
    assert!(picture.is_animated(), "{name}: animated");
    for (index, (frame, (image, delay))) in picture.frames.iter().zip(want).enumerate() {
        let name = format!("{name}, frame {index}");
        assert_eq!(frame.delay, Duration::from_millis(*delay), "{name}: delay");
        assert_image(&name, &frame.image, image, 0);
    }
    assert_eq!(picture.loops, loops, "{name}: loops");
}

#[track_caller]
pub fn check_refused(name: &str, bytes: &[u8]) {
    assert!(
        decode_picture(bytes, MAX_PIXELS).is_err(),
        "{name}: the specification calls this file invalid"
    );
}

/// Malformed input may be refused or give a partial picture; it must only not
/// panic. A picture that does come back has the right number of pixels.
#[track_caller]
pub fn check_survives(name: &str, bytes: &[u8]) {
    if let Ok(picture) = decode_picture(bytes, MAX_PIXELS) {
        assert!(!picture.frames.is_empty(), "{name}: a picture has a frame");
        for frame in &picture.frames {
            let size = u64::from(frame.image.width) * u64::from(frame.image.height);
            assert_eq!(
                frame.image.pixels.len() as u64,
                size,
                "{name}: number of pixels"
            );
        }
    }
}

/// A small deterministic generator (xorshift64*), so that every run sees the
/// same data.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32
    }

    pub fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }

    pub fn byte(&mut self) -> u8 {
        self.next() as u8
    }

    pub fn pixel(&mut self) -> [u8; 4] {
        self.next().to_be_bytes()
    }
}

/// Independent random pixels, alpha included.
pub fn noise(width: u32, height: u32, seed: u64) -> Rgba {
    let mut random = Random::new(seed);
    Rgba::from_fn(width, height, |_, _| random.pixel())
}

/// A RIFF chunk (RFC 9649 section 2.3): an odd payload is padded with a zero
/// byte that its size does not count.
pub fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = tag.to_vec();
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// A WebP file around already framed chunks (RFC 9649 section 2.4).
pub fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body = chunks.concat();
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32 + 4).to_le_bytes());
    out.extend(b"WEBP");
    out.extend(body);
    out
}

/// The payload of a WebP file's first chunk called `tag`.
pub fn webp_chunk(file: &[u8], tag: &[u8; 4]) -> Vec<u8> {
    let mut at = 12;
    loop {
        let size = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        if &file[at..at + 4] == tag {
            return file[at + 8..at + 8 + size].to_vec();
        }
        at += 8 + size + size % 2;
    }
}

pub const VP8X_ANIMATION: u8 = 0x02;
pub const VP8X_XMP: u8 = 0x04;
pub const VP8X_EXIF: u8 = 0x08;
pub const VP8X_ALPHA: u8 = 0x10;
pub const VP8X_ICC: u8 = 0x20;

/// A 'VP8X' chunk (RFC 9649 section 2.7, figure 7).
pub fn vp8x(flags: u8, width: u32, height: u32) -> Vec<u8> {
    let mut payload = vec![flags, 0, 0, 0];
    payload.extend(&(width - 1).to_le_bytes()[..3]);
    payload.extend(&(height - 1).to_le_bytes()[..3]);
    chunk(b"VP8X", &payload)
}
