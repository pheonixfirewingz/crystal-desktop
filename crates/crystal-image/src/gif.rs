//! Crystal's own GIF decoder (87a and 89a), from the GIF89a specification:
//! LZW data, interlacing, local palettes, transparency, and animation with
//! every disposal method. Plain text and comments are skipped.

use crate::{ArgbImage, Frame, frame_delay};
use std::io;

/// Most codes an LZW table holds (12-bit codes).
const MAX_CODES: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn ends_early() -> io::Error {
    invalid("The GIF data ends early.")
}

/// Reads the file front to back.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or_else(ends_early)?;
        self.0 = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    /// The next data sub-block; empty for the one that ends a list.
    fn block(&mut self) -> io::Result<&'a [u8]> {
        let size = self.byte()?;
        self.take(usize::from(size))
    }

    fn skip_blocks(&mut self) -> io::Result<()> {
        while !self.block()?.is_empty() {}
        Ok(())
    }

    /// Colours as opaque ARGB, for a palette of the size `flags` gives.
    fn palette(&mut self, flags: u8) -> io::Result<Vec<u32>> {
        let bytes = self.take(3 << ((flags & 7) + 1))?;
        Ok(bytes
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| u32::from_be_bytes([0xff, r, g, b]))
            .collect())
    }
}

fn number(bytes: &[u8]) -> usize {
    usize::from(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// The logical screen's width and height, without decoding.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    let screen = data.get(6..10)?;
    Some((number(screen) as u32, number(&screen[2..]) as u32))
}

/// What a frame leaves behind once it has been shown.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Disposal {
    #[default]
    Keep,
    Clear,
    Restore,
}

/// Section 23: how the next image is drawn.
#[derive(Clone, Copy, Default)]
struct Control {
    disposal: Disposal,
    transparent: Option<u8>,
    /// Hundredths of a second.
    delay: u16,
}

/// Decodes a GIF: its frames, composited, and how often it plays (0:
/// forever). The frames together hold at most `max_pixels`; of a longer
/// animation, or with `first_only`, only the first frame is returned.
pub(crate) fn decode(
    data: &[u8],
    max_pixels: usize,
    first_only: bool,
) -> io::Result<(Vec<Frame>, u32)> {
    let mut reader = Reader(data);
    if !matches!(reader.take(6)?, b"GIF87a" | b"GIF89a") {
        return Err(invalid("This is not a GIF picture."));
    }
    let screen = reader.take(7)?;
    let (width, height) = (number(screen), number(&screen[2..]));
    if width * height == 0 {
        return Err(invalid("The picture has no pixels."));
    }
    if width * height > max_pixels {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The picture is too large.",
        ));
    }
    let palette = if screen[4] & 0x80 != 0 {
        reader.palette(screen[4])?
    } else {
        Vec::new()
    };

    // Without a loop extension an animation plays once.
    let mut loops = 1;
    let mut control = Control::default();
    let mut canvas = vec![0u32; width * height];
    let mut frames: Vec<Frame> = Vec::new();
    loop {
        // A file that just stops, or goes wrong, after a whole frame still
        // shows what came before.
        let next = match read_block(&mut reader, &mut control, &mut loops) {
            Ok(Block::Image(descriptor)) => descriptor,
            Ok(Block::Other) => continue,
            Ok(Block::End) => break,
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(error),
        };
        if (frames.len() + 1).saturating_mul(width * height) > max_pixels {
            // Too long to keep in memory: the first frame alone.
            frames.truncate(1);
            break;
        }
        let area = Area::new(next, width, height);
        let shown = std::mem::take(&mut control);
        let before = (shown.disposal == Disposal::Restore).then(|| canvas.clone());
        let drawn = draw(
            &mut reader,
            &area,
            next[8],
            &palette,
            shown.transparent,
            &mut canvas,
        );
        match drawn {
            Ok(()) => {}
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(error),
        }
        let image = ArgbImage {
            width: width as u32,
            height: height as u32,
            pixels: canvas.clone(),
        };
        frames.push(Frame {
            image,
            delay: frame_delay(u64::from(shown.delay) * 10),
        });
        if first_only {
            break;
        }
        match shown.disposal {
            Disposal::Keep => {}
            Disposal::Clear => {
                for row in canvas
                    .chunks_exact_mut(width)
                    .skip(area.y)
                    .take(area.height)
                {
                    let end = (area.x + area.width).min(width);
                    if let Some(span) = row.get_mut(area.x..end) {
                        span.fill(0);
                    }
                }
            }
            Disposal::Restore => {
                if let Some(before) = before {
                    canvas = before;
                }
            }
        }
    }
    if frames.is_empty() {
        return Err(invalid("The GIF holds no picture."));
    }
    Ok((frames, loops))
}

enum Block<'a> {
    /// An image descriptor, without its introducer.
    Image(&'a [u8]),
    /// An extension, already taken into account.
    Other,
    End,
}

/// Reads the next extension or image descriptor.
fn read_block<'a>(
    reader: &mut Reader<'a>,
    control: &mut Control,
    loops: &mut u32,
) -> io::Result<Block<'a>> {
    match reader.byte()? {
        0x2c => return Ok(Block::Image(reader.take(9)?)),
        0x3b => return Ok(Block::End),
        // Some encoders leave stray zeros between blocks.
        0x00 => return Ok(Block::Other),
        0x21 => {}
        _ => return Err(invalid("The GIF holds an unknown block.")),
    }
    match reader.byte()? {
        0xf9 => {
            let block = reader.block()?;
            if let &[flags, low, high, transparent, ..] = block {
                *control = Control {
                    disposal: match flags >> 2 & 7 {
                        2 => Disposal::Clear,
                        3 => Disposal::Restore,
                        _ => Disposal::Keep,
                    },
                    transparent: (flags & 1 != 0).then_some(transparent),
                    delay: u16::from_le_bytes([low, high]),
                };
            }
            if !block.is_empty() {
                reader.skip_blocks()?;
            }
        }
        0xff => {
            let name = reader.block()?;
            let looping = matches!(name, b"NETSCAPE2.0" | b"ANIMEXTS1.0");
            if !name.is_empty() {
                loop {
                    let block = reader.block()?;
                    if block.is_empty() {
                        break;
                    }
                    if let (true, &[1, low, high, ..]) = (looping, block) {
                        // The number of repeats after the first play.
                        *loops = match u16::from_le_bytes([low, high]) {
                            0 => 0,
                            repeats => u32::from(repeats) + 1,
                        };
                    }
                }
            }
        }
        // Plain text is a graphic of its own, so it uses up the control.
        0x01 => {
            reader.skip_blocks()?;
            *control = Control::default();
        }
        _ => reader.skip_blocks()?,
    }
    Ok(Block::Other)
}

/// Where an image lies on the screen.
struct Area {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    screen_width: usize,
    screen_height: usize,
    interlaced: bool,
}

impl Area {
    fn new(descriptor: &[u8], screen_width: usize, screen_height: usize) -> Self {
        Self {
            x: number(descriptor),
            y: number(&descriptor[2..]),
            width: number(&descriptor[4..]),
            height: number(&descriptor[6..]),
            screen_width,
            screen_height,
            interlaced: descriptor[8] & 0x40 != 0,
        }
    }

    /// The image row stored `index`th (appendix E).
    fn row(&self, index: usize) -> usize {
        if !self.interlaced {
            return index;
        }
        let mut index = index;
        for (start, step) in [(0, 8), (4, 8), (2, 4)] {
            let rows = self.height.saturating_sub(start).div_ceil(step);
            if index < rows {
                return start + index * step;
            }
            index -= rows;
        }
        1 + index * 2
    }
}

/// Draws one image onto the canvas, leaving out what lies off the screen.
/// Data that stops early leaves the rest as it was; having none is an
/// error.
fn draw(
    reader: &mut Reader<'_>,
    area: &Area,
    flags: u8,
    palette: &[u32],
    transparent: Option<u8>,
    canvas: &mut [u32],
) -> io::Result<()> {
    let local;
    let palette = if flags & 0x80 != 0 {
        local = reader.palette(flags)?;
        &local
    } else {
        palette
    };
    if palette.is_empty() {
        return Err(invalid("The GIF has no colours."));
    }
    let code_size = u32::from(reader.byte()?);
    if !(1..=8).contains(&code_size) {
        return Err(invalid("The GIF has a bad code size."));
    }
    let mut data = Vec::new();
    loop {
        match reader.block() {
            Ok([]) => break,
            Ok(block) => data.extend_from_slice(block),
            Err(_) => {
                // Cut short: use what there is.
                data.extend_from_slice(reader.0.get(1..).unwrap_or_default());
                reader.0 = &[];
                break;
            }
        }
    }

    let total = area.width * area.height;
    if total == 0 {
        return Ok(());
    }
    let (mut column, mut stored_row) = (0, 0);
    // The canvas offset of the current row, if it is on the screen.
    let row_start = |stored_row: usize| {
        let y = area.y + area.row(stored_row);
        (y < area.screen_height).then_some(y * area.screen_width)
    };
    let mut start = row_start(0);
    let written = unpack(&data, code_size, |index| {
        if let Some(start) = start
            && area.x + column < area.screen_width
            && transparent != Some(index)
            && let Some(&color) = palette.get(usize::from(index))
        {
            canvas[start + area.x + column] = color;
        }
        column += 1;
        if column == area.width {
            column = 0;
            stored_row += 1;
            if stored_row == area.height
                || (!area.interlaced && area.y + stored_row >= area.screen_height)
            {
                return false;
            }
            start = row_start(stored_row);
        }
        true
    });
    if written { Ok(()) } else { Err(ends_early()) }
}

/// Appendix F: LZW. Passes each value to `write` until it returns false,
/// the data ends, or a code makes no sense. Returns whether there were any.
fn unpack(data: &[u8], code_size: u32, mut write: impl FnMut(u8) -> bool) -> bool {
    let clear = 1usize << code_size;
    let end = clear + 1;
    // Each code is another code's string and one more value.
    let mut prefix = [0u16; MAX_CODES];
    let mut suffix = [0u8; MAX_CODES];
    let mut stack = Vec::with_capacity(MAX_CODES);
    let mut next = clear + 2;
    let mut width = code_size + 1;
    let mut previous: Option<usize> = None;
    let mut first = 0u8;
    let mut any = false;
    let mut buffer = 0u32;
    let mut bits = 0;
    let mut bytes = data.iter();
    loop {
        while bits < width {
            let Some(&byte) = bytes.next() else {
                return any;
            };
            buffer |= u32::from(byte) << bits;
            bits += 8;
        }
        let code = (buffer & ((1 << width) - 1)) as usize;
        buffer >>= width;
        bits -= width;
        if code == clear {
            next = clear + 2;
            width = code_size + 1;
            previous = None;
            continue;
        }
        if code == end {
            return any;
        }
        // A code may be the one about to be defined, or a known one.
        let mut at = code;
        match previous {
            Some(previous) if code == next && next < MAX_CODES => {
                stack.push(first);
                at = previous;
            }
            Some(_) if code < next => {}
            None if code < clear => {}
            _ => return any,
        }
        while at >= clear {
            stack.push(suffix[at]);
            at = usize::from(prefix[at]);
        }
        first = at as u8;
        stack.push(first);
        while let Some(value) = stack.pop() {
            any = true;
            if !write(value) {
                return true;
            }
        }
        if let Some(previous) = previous
            && next < MAX_CODES
        {
            prefix[next] = previous as u16;
            suffix[next] = first;
            next += 1;
            // A full table keeps 12-bit codes until it is cleared.
            if next == 1 << width && width < 12 {
                width += 1;
            }
        }
        previous = Some(code);
    }
}
