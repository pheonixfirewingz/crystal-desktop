//! JPEG XL (ISO/IEC 18181): files with or without a container, still or
//! moving, lossless or not.
//!
//! The final standard is sold; this is written from the free draft of it,
//! the authors' description of the format, and what open decoders do. See
//! `references/image/README.md`.

mod bits;
mod color;
mod dct;
mod entropy;
mod features;
mod filter;
mod frame;
mod header;
mod mix;
mod modular;
mod plane;
mod vardct;
mod weights;

use crate::{ArgbImage, Frame, frame_delay, premultiply};
use bits::Bits;
use color::Colors;
use frame::{Earlier, Sections};
use header::{ExtraKind, FrameHeader, FrameKind, ImageHeader};
use mix::{Canvas, Saved};
use plane::Plane;
use std::borrow::Cow;
use std::io;
use std::rc::Rc;
use std::time::Duration;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

const CONTAINER: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n";

/// The boxes of a container: their kind and content.
struct Boxes<'a>(&'a [u8]);

impl<'a> Iterator for Boxes<'a> {
    type Item = (&'a [u8], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (head, rest) = self.0.split_at_checked(8)?;
        let kind = &head[4..];
        let size = u32::from_be_bytes(head[..4].try_into().ok()?);
        let (size, rest) = match size {
            // To the end of the file.
            0 => (rest.len(), rest),
            1 => {
                let (large, rest) = rest.split_at_checked(8)?;
                let size = u64::from_be_bytes(large.try_into().ok()?).checked_sub(16)?;
                (usize::try_from(size).unwrap_or(usize::MAX), rest)
            }
            size => ((size as usize).checked_sub(8)?, rest),
        };
        let (content, after) = rest.split_at(size.min(rest.len()));
        self.0 = after;
        Some((kind, content))
    }
}

/// The codestream in `data`: all there is, or at least `enough` bytes of it.
fn codestream(data: &[u8], enough: usize) -> io::Result<Cow<'_, [u8]>> {
    if !data.starts_with(CONTAINER) {
        return Ok(Cow::Borrowed(data));
    }
    let mut parts = Vec::new();
    let mut next = 0;
    for (kind, content) in Boxes(data) {
        if parts.len() >= enough {
            break;
        }
        match kind {
            b"jxlc" if parts.is_empty() => return Ok(Cow::Borrowed(content)),
            b"jxlp" => {
                let Some((number, content)) = content.split_at_checked(4) else {
                    break;
                };
                let number = u32::from_be_bytes(number.try_into().unwrap_or([0xff; 4]));
                const LAST: u32 = 1 << 31;
                if number & !LAST != next {
                    // What follows a missing part is of no use.
                    break;
                }
                parts.extend_from_slice(content);
                next += 1;
                if number & LAST != 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return Err(invalid("a JPEG XL file holds no picture"));
    }
    Ok(Cow::Owned(parts))
}

/// The size a file declares, before any turn.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    header::size(&codestream(data, 64).ok()?)
}

/// The frames, how often they play, and how they are turned (as in EXIF).
pub(crate) fn decode(
    data: &[u8],
    max_pixels: usize,
    first_only: bool,
) -> io::Result<(Vec<Frame>, u32, u8)> {
    let codestream = codestream(data, usize::MAX)?;
    let codestream = codestream
        .strip_prefix(&[0xff, 0x0a])
        .ok_or_else(|| invalid("not a JPEG XL codestream"))?;
    let mut bits = Bits::new(codestream);
    let image = ImageHeader::read(&mut bits)?;
    let pixels = u64::from(image.width) * u64::from(image.height);
    if pixels == 0 || pixels > max_pixels as u64 {
        return Err(invalid("JPEG XL picture is empty or too large"));
    }
    if image
        .extras
        .iter()
        .any(|extra| matches!(extra.kind, ExtraKind::Black))
    {
        return Err(unsupported("JPEG XL pictures for print"));
    }
    image.skip_profile(&mut bits)?;
    if let Some(size) = image.preview {
        bits.align()?;
        let header = FrameHeader::read(&mut bits, &image, size)?;
        Sections::read(&mut bits, &header)?;
    }
    let mut decoder = Decoder::new(&image, max_pixels);
    let mut frames: Vec<Frame> = Vec::new();
    loop {
        match decoder.frame(&mut bits) {
            Ok(Step::Hidden) => {}
            Ok(Step::Shown { frame, is_last }) => {
                // Too much to keep: the first frame stands for all.
                let too_many = (frames.len() as u64 + 1) * pixels > max_pixels as u64;
                if too_many && !frames.is_empty() {
                    frames.truncate(1);
                    break;
                }
                frames.push(frame);
                if is_last || first_only {
                    break;
                }
            }
            // What came before the damage is worth showing.
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(error),
        }
    }
    let loops = image
        .animation
        .as_ref()
        .map_or(0, |animation| animation.loops);
    Ok((frames, loops, image.orientation))
}

enum Step {
    Hidden,
    Shown { frame: Frame, is_last: bool },
}

struct Decoder<'a> {
    image: &'a ImageHeader,
    colors: Colors,
    saved: Saved,
    /// Frames of 1/8 size, 1/64, and so on.
    lows: [Option<[Plane; 3]>; 5],
    counts: (u32, u32),
    max_pixels: u64,
    /// How many more pixels may be decoded that are not shown.
    hidden_left: u64,
}

impl<'a> Decoder<'a> {
    fn new(image: &'a ImageHeader, max_pixels: usize) -> Self {
        // Hidden frames may be larger than the picture, within reason.
        let max_pixels = (max_pixels as u64).max(1 << 22);
        Self {
            image,
            colors: Colors::new(image.color, image.opsin, image.intensity, image.xyb),
            saved: Saved::default(),
            lows: Default::default(),
            counts: (0, 0),
            max_pixels,
            hidden_left: max_pixels.saturating_mul(16),
        }
    }

    fn frame(&mut self, bits: &mut Bits<'_>) -> io::Result<Step> {
        let image = self.image;
        bits.align()?;
        let header = FrameHeader::read(bits, image, (image.width, image.height))?;
        let sections = Sections::read(bits, &header)?;

        let pixels = u64::from(header.width) * u64::from(header.height);
        let samples = pixels.saturating_mul(3 + image.extras.len() as u64);
        if pixels > self.max_pixels || samples > self.max_pixels.saturating_mul(8) {
            return Err(unsupported("so large a JPEG XL frame"));
        }
        if header.is_shown() {
            self.counts = (self.counts.0 + 1, 0);
        } else {
            self.counts.1 += 1;
            self.hidden_left = self
                .hidden_left
                .checked_sub(pixels)
                .ok_or_else(|| unsupported("so many hidden JPEG XL frames"))?;
        }

        let low = match header.uses_low {
            true => self.lows[header.level as usize].clone(),
            false => None,
        };
        if header.uses_low && low.is_none() {
            return Err(invalid("a JPEG XL frame's low frequencies are missing"));
        }
        let earlier = Earlier {
            saved: &self.saved,
            low,
            counts: self.counts,
        };
        let mut canvas = frame::decode(image, &header, sections, earlier)?;

        if header.kind == FrameKind::Low {
            self.lows[header.level as usize - 1] = canvas.try_into().ok();
            return Ok(Step::Hidden);
        }
        let is_kept = header.can_be_reference();
        if is_kept && header.saved_raw {
            if !header.is_shown() {
                self.saved[header.save_as] = Some(Rc::new(canvas));
                return Ok(Step::Hidden);
            }
            self.saved[header.save_as] = Some(Rc::new(canvas.clone()));
        }
        if let [first, second, third, ..] = canvas.as_mut_slice() {
            let (first, second, third) = (&mut first.data, &mut second.data, &mut third.data);
            if header.ycbcr {
                color::from_ycbcr(first, second, third);
            } else if image.xyb {
                self.colors.own_from_xyb(first, second, third);
            }
        }
        if header.is_normal() {
            let mut blendings = vec![header.blending];
            blendings.extend(&header.extra_blending);
            let place = (header.x, header.y);
            canvas = mix::compose(image, canvas, place, &blendings, &self.saved);
        }
        let step = if header.is_shown() {
            Step::Shown {
                frame: Frame {
                    image: self.pixels(&canvas),
                    delay: self.delay(header.duration),
                },
                is_last: header.is_last,
            }
        } else {
            Step::Hidden
        };
        if is_kept && !header.saved_raw {
            self.saved[header.save_as] = Some(Rc::new(canvas));
        }
        Ok(step)
    }

    fn delay(&self, duration: u32) -> Duration {
        let Some(animation) = &self.image.animation else {
            return Duration::ZERO;
        };
        let ticks = u64::from(duration) * u64::from(animation.seconds) * 1000;
        frame_delay(ticks / u64::from(animation.ticks))
    }

    /// The picture as it is shown.
    fn pixels(&self, canvas: &Canvas) -> ArgbImage {
        let (colors, extras) = canvas.split_at(3);
        let kinds = self.image.extras.iter().map(|extra| &extra.kind);
        let mut alpha = None;
        let mut spots = Vec::new();
        for (kind, plane) in kinds.zip(extras) {
            match kind {
                ExtraKind::Alpha { premultiplied } if alpha.is_none() => {
                    alpha = Some((plane, *premultiplied));
                }
                ExtraKind::Spot(color) if !self.image.is_grey() => spots.push((plane, color)),
                _ => {}
            }
        }
        let finishes = self.colors.needs_finish();
        let mut pixels = Vec::with_capacity(colors[0].data.len());
        for (at, ((&red, &green), &blue)) in colors[0]
            .data
            .iter()
            .zip(&colors[1].data)
            .zip(&colors[2].data)
            .enumerate()
        {
            let mut color = [red, green, blue];
            let (alpha, premultiplied) =
                alpha.map_or((1.0, false), |(plane, how)| (plane.data[at], how));
            for (plane, [r, g, b, solidity]) in &spots {
                let share = plane.data[at] * solidity;
                for (value, spot) in color.iter_mut().zip([r, g, b]) {
                    *value = share * spot + (1.0 - share) * *value;
                }
            }
            if finishes {
                if premultiplied && alpha > 0.0 {
                    let straight = color.map(|value| value / alpha);
                    color = self.colors.finish(straight).map(|value| value * alpha);
                } else {
                    color = self.colors.finish(color);
                }
            }
            let byte = |value: f32| (value * 255.0 + 0.5) as u8;
            let [red, green, blue] = color.map(byte);
            let alpha = byte(alpha);
            pixels.push(if premultiplied {
                let [red, green, blue] = [red, green, blue].map(|v| u32::from(v.min(alpha)));
                u32::from(alpha) << 24 | red << 16 | green << 8 | blue
            } else {
                premultiply(red, green, blue, alpha)
            });
        }
        ArgbImage {
            width: colors[0].width as u32,
            height: colors[0].height as u32,
            pixels,
        }
    }
}
