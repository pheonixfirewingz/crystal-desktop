//! SHM buffer reading, damage unioning, and transparent-surface trimming.

use super::Buffer;
use crate::desktop::DamageHistory;
use crystal_renderer::{Rect, ScrolledPixels};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Damage coordinates beyond any supported buffer are clamped here.
pub(super) const MAX_DAMAGE_EXTENT: i32 = 16_384;

pub(super) fn union_damage(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.width as i32).max(b.x + b.width as i32);
    let bottom = (a.y + a.height as i32).max(b.y + b.height as i32);
    Rect {
        x,
        y,
        width: (right - x) as u32,
        height: (bottom - y) as u32,
    }
}

/// Reads `rows` × `columns` of the `width`-wide crop of `buffer` that
/// starts at `origin` into `pixels`, straight from the client's pool.
/// Positioned reads only: peer memory is never mapped.
pub(super) fn read_buffer_rows(
    buffer: &Buffer,
    pixels: &mut [u32],
    (width, origin): (usize, (usize, usize)),
    rows: std::ops::Range<usize>,
    columns: std::ops::Range<usize>,
) -> io::Result<()> {
    if rows.is_empty() || columns.is_empty() {
        return Ok(());
    }
    let offset =
        buffer.offset + (rows.start + origin.1) * buffer.stride + (columns.start + origin.0) * 4;
    crystal_sys::shm::read_pixel_rows(
        &buffer.file,
        offset as u64,
        buffer.stride,
        &mut pixels[rows.start * width + columns.start..(rows.end - 1) * width + columns.end],
        width,
        columns.len(),
    )
}

/// A committed SHM pixel buffer paired with its damage history.
pub(super) type PixelFrame = (Arc<[u32]>, DamageHistory);

/// Reads the pixels of `scrolled`'s narrow rectangles that the client packed
/// together, to the start of `pixels`. Returns how many rectangles that was.
pub(super) fn read_packed(
    buffer: &Buffer,
    scrolled: &ScrolledPixels,
    pixels: &mut [u32],
) -> io::Result<usize> {
    let Some(at) = scrolled.packed else {
        return Ok(0);
    };
    let narrow = scrolled.narrow(buffer.width);
    let len = pixels_of(narrow);
    if len > 0 {
        let row = len * 4;
        crystal_sys::shm::read_pixel_rows(
            &buffer.file,
            u64::from(at),
            row,
            &mut pixels[..len],
            len,
            len,
        )?;
    }
    Ok(narrow.len())
}

/// How many pixels `rects` have together.
pub(super) fn pixels_of(rects: &[Rect]) -> usize {
    rects
        .iter()
        .map(|rect| rect.width as usize * rect.height as usize)
        .sum()
}

/// The damage of a scrolled commit: all it says, whatever the client sent.
pub(super) fn scrolled_damage(damage: Rect, scrolled: &ScrolledPixels) -> Rect {
    scrolled
        .changed
        .iter()
        .copied()
        .fold(union_damage(damage, scrolled.area), union_damage)
}

/// How long after a commit a surface still counts as drawing steadily: longer
/// than a blinking cursor pauses, but not a seconds clock, which would then
/// wake its thread once more every second to free what it kept.
const SPARE_LIFETIME: Duration = Duration::from_millis(750);

/// A surface's recycled pixels, kept only while it draws steadily: that saves
/// an allocation and a full copy per frame, but is a second full-size buffer
/// per window.
pub(super) struct SparePixels {
    last_commit: Instant,
    frame: Option<PixelFrame>,
}

impl SparePixels {
    /// The entry after a commit at `now`: `frame` is kept only if the surface
    /// also committed shortly before (`previous`).
    pub(super) fn after_commit(
        previous: Option<Instant>,
        frame: Option<PixelFrame>,
        now: Instant,
    ) -> Self {
        let steady = previous.is_some_and(|at| now.duration_since(at) <= SPARE_LIFETIME);
        Self {
            last_commit: now,
            frame: frame.filter(|_| steady),
        }
    }

    pub(super) fn has_frame(&self) -> bool {
        self.frame.is_some()
    }

    pub(super) fn into_parts(self) -> (Instant, Option<PixelFrame>) {
        (self.last_commit, self.frame)
    }
}

/// Frees the spare pixels of surfaces that stopped drawing.
pub(super) fn drop_unused_spares(spares: &mut HashMap<u32, SparePixels>, now: Instant) {
    spares.retain(|_, spare| now.duration_since(spare.last_commit) < SPARE_LIFETIME);
}

/// When [`drop_unused_spares`] next frees pixels: one wakeup after a surface
/// stops drawing, and none while there is nothing to free.
pub(super) fn spares_deadline(spares: &HashMap<u32, SparePixels>) -> Option<Instant> {
    spares
        .values()
        .filter(|spare| spare.has_frame())
        .map(|spare| spare.last_commit + SPARE_LIFETIME)
        .min()
}

/// Pixels, damage history, and optional recycled spare buffer of a committed
/// buffer kept whole: `full` is the cropped buffer. Without `shm` (a dma-buf)
/// only the damage is kept. With `scrolled`, the last pixels are moved and
/// only what it says changed is read.
pub(super) fn read_whole(
    shm: Option<&Buffer>,
    read_shape: (usize, (usize, usize)),
    full: Rect,
    damaged: Option<Rect>,
    scrolled: Option<ScrolledPixels>,
    previous: Option<PixelFrame>,
    mut spare: Option<PixelFrame>,
) -> io::Result<(Arc<[u32]>, DamageHistory, Option<PixelFrame>)> {
    let (width, height) = (full.width, full.height);
    let len = width as usize * height as usize;
    // The surface's history continues even when its old pixels cannot be
    // reused: a GPU backend frees the wallpaper's copy once uploaded, and a
    // restarted count would make the next wallpaper look unchanged.
    let prior = previous.as_ref().map(|(_, history)| history.clone());
    // A dma-buf commit left no pixels to copy from.
    let previous = previous.filter(|(pixels, _)| shm.is_none() || pixels.len() == len);
    Ok(match (shm, previous, damaged) {
        // The GPU renderer reads a dma-buf itself; only the damage is kept.
        (None, previous, damaged) => {
            let history = match (previous, damaged) {
                (Some((_, history)), Some(rect)) => history.after(rect),
                (Some((_, history)), None) => history,
                (None, _) => DamageHistory::default().after(full),
            };
            (Arc::from([]), history, None)
        }
        (Some(buffer), Some((mut old, history)), Some(rect)) if old.len() == len => {
            debug_assert!(buffer.size >= len * 4);
            let rect = scrolled
                .as_ref()
                .map_or(rect, |scrolled| scrolled_damage(rect, scrolled));
            let read = |pixels: &mut [u32]| {
                let mut changed = scrolled
                    .as_ref()
                    .map_or(std::slice::from_ref(&rect), |scrolled| &scrolled.changed);
                if let Some(scrolled) = &scrolled {
                    let mut packed = vec![0; pixels_of(scrolled.narrow(buffer.width))];
                    let count = read_packed(buffer, scrolled, &mut packed)?;
                    let mut rest = &packed[..];
                    for &rect in &changed[..count] {
                        let (piece, after) = rest.split_at(pixels_of(&[rect]));
                        copy_rect(piece, rect, pixels, full, rect);
                        rest = after;
                    }
                    changed = &changed[count..];
                }
                changed.iter().try_for_each(|rect| {
                    read_buffer_rows(
                        buffer,
                        pixels,
                        read_shape,
                        rect.y as usize..(rect.y as usize + rect.height as usize),
                        rect.x as usize..(rect.x as usize + rect.width as usize),
                    )
                })
            };
            // If no other snapshot holds `old`, update it in place without
            // allocating or retaining a second full-size spare buffer.
            if let Some(target) = Arc::get_mut(&mut old) {
                if let Some(scrolled) = &scrolled {
                    scrolled.move_in(target, width as usize);
                }
                read(target)?;
                return Ok((old, history.after(rect), None));
            }
            let mut pixels = if let Some((mut reused, spare_history)) =
                spare.take().filter(|(b, _)| b.len() == len)
                && let Some(target) = Arc::get_mut(&mut reused)
            {
                // What the spare missed, but not what is read next anyway.
                let missed = history.since(&spare_history).unwrap_or(full);
                if let Some(missed) = missed.intersect(full) {
                    // A scroll needs what lies around the moved area too.
                    let replaced = scrolled.as_ref().map_or(rect, |scrolled| scrolled.area);
                    for part in missed.around(replaced) {
                        copy_rect(&old, full, target, full, part);
                    }
                }
                reused
            } else if rect == full && scrolled.is_none() {
                vec![0u32; len].into()
            } else {
                Arc::from(&old[..])
            };
            let target = Arc::get_mut(&mut pixels).expect("destination pixels are unique");
            if let Some(scrolled) = &scrolled {
                scrolled.copy(&old, target, width as usize);
            }
            read(target)?;
            let next_history = history.after(rect);
            (pixels, next_history, Some((old, history)))
        }
        // A commit without damage changes nothing visible.
        (Some(_), Some((old, history)), None) => (old, history, spare),
        (Some(buffer), _, _) => {
            let mut pixels = if let Some((mut reused, _)) =
                spare.take().filter(|(b, _)| b.len() == len)
                && Arc::get_mut(&mut reused).is_some()
            {
                reused
            } else {
                vec![0u32; len].into()
            };
            let target = Arc::get_mut(&mut pixels).expect("new pixels are unique");
            read_buffer_rows(
                buffer,
                target,
                read_shape,
                0..height as usize,
                0..width as usize,
            )?;
            (pixels, prior.unwrap_or_default().after(full), None)
        }
    })
}

/// Rows scanned at a time while finding a trimmed buffer's drawn part.
const TRIM_SCAN_ROWS: usize = 32;

/// Like [`read_whole`], but keeps only the bounding box of the buffer's
/// non-transparent pixels (in `full`'s coordinates, returned alongside):
/// everything outside it is transparent. Damage that draws outside the box
/// grows it; damage that clears one of its edges shrinks it (from the kept
/// pixels, without reading the client again). No full-size copy is made.
pub(super) fn read_trimmed(
    buffer: &Buffer,
    read_shape: (usize, (usize, usize)),
    full: Rect,
    damaged: Option<Rect>,
    previous: Option<(Arc<[u32]>, DamageHistory, Rect)>,
) -> io::Result<(Arc<[u32]>, DamageHistory, Rect)> {
    let (_, origin) = read_shape;
    let (old, history, bounds) = match (previous, damaged) {
        (Some(previous), None) => return Ok(previous),
        (Some(previous), Some(rect)) if rect != full => previous,
        (previous, _) => {
            let history = previous.map(|(_, history, _)| history).unwrap_or_default();
            let (pixels, bounds) = read_drawn(buffer, read_shape, full)?;
            return Ok((pixels, history.after(local_rect(bounds)), bounds));
        }
    };
    let rect = damaged.expect("matched above");
    let mut damage = vec![0u32; rect.width as usize * rect.height as usize];
    read_buffer_rows(
        buffer,
        &mut damage,
        (
            rect.width as usize,
            (origin.0 + rect.x as usize, origin.1 + rect.y as usize),
        ),
        0..rect.height as usize,
        0..rect.width as usize,
    )?;
    let drawn = drawn_bounds(&damage, rect.width as usize, 0).map(|inner| Rect {
        x: rect.x + inner.x,
        y: rect.y + inner.y,
        ..inner
    });
    let grown = drawn.map_or(bounds, |drawn| union_damage(bounds, drawn));
    let Some(inside) = rect.intersect(grown) else {
        return Ok((old, history, bounds));
    };
    let mut pixels: Arc<[u32]> = if grown == bounds {
        Arc::from(&old[..])
    } else {
        // Place the old box inside the larger one.
        let mut pixels = vec![0u32; grown.width as usize * grown.height as usize];
        copy_rect(&old, bounds, &mut pixels, grown, bounds);
        pixels.into()
    };
    drop(old);
    let target = Arc::get_mut(&mut pixels).expect("freshly copied pixels are unique");
    copy_rect(&damage, rect, target, grown, inside);
    drop(damage);
    let (pixels, kept) = if edges_drawn(&pixels, grown) {
        (pixels, grown)
    } else {
        crop_to_drawn(&pixels, grown)
    };
    let changed = if kept == bounds {
        Rect {
            x: inside.x - kept.x,
            y: inside.y - kept.y,
            ..inside
        }
    } else {
        local_rect(kept)
    };
    Ok((pixels, history.after(changed), kept))
}

/// `rect` moved to the origin.
fn local_rect(rect: Rect) -> Rect {
    Rect { x: 0, y: 0, ..rect }
}

/// Whether each edge row and column of `pixels` (covering `bounds`) has a
/// drawn pixel, so the box is still tight.
fn edges_drawn(pixels: &[u32], bounds: Rect) -> bool {
    let (width, height) = (bounds.width as usize, bounds.height as usize);
    let row = |y: usize| pixels[y * width..(y + 1) * width].iter().any(|&p| p != 0);
    let column = |x: usize| (0..height).any(|y| pixels[y * width + x] != 0);
    row(0) && row(height - 1) && column(0) && column(width - 1)
}

/// The drawn part of `pixels` (covering `bounds`) and its box; one
/// transparent pixel at the box's corner when nothing is drawn.
fn crop_to_drawn(pixels: &[u32], bounds: Rect) -> (Arc<[u32]>, Rect) {
    let Some(inner) = drawn_bounds(pixels, bounds.width as usize, 0) else {
        let empty = Rect {
            width: 1,
            height: 1,
            ..bounds
        };
        return (Arc::from([0u32]), empty);
    };
    let tight = Rect {
        x: bounds.x + inner.x,
        y: bounds.y + inner.y,
        ..inner
    };
    let mut cropped = vec![0u32; tight.width as usize * tight.height as usize];
    copy_rect(pixels, bounds, &mut cropped, tight, tight);
    (cropped.into(), tight)
}

/// Copies the part `area` of `from` (covering `from_rect`) into `to`
/// (covering `to_rect`); all three are in the same coordinates.
fn copy_rect(from: &[u32], from_rect: Rect, to: &mut [u32], to_rect: Rect, area: Rect) {
    let width = area.width as usize;
    if width == 0 {
        return;
    }
    for row in 0..area.height as usize {
        let y = area.y as usize + row;
        let source =
            (y - from_rect.y as usize) * from_rect.width as usize + (area.x - from_rect.x) as usize;
        let target =
            (y - to_rect.y as usize) * to_rect.width as usize + (area.x - to_rect.x) as usize;
        to[target..target + width].copy_from_slice(&from[source..source + width]);
    }
}

/// Finds the drawn part of the cropped buffer `full` and reads just that.
/// A buffer with nothing drawn keeps one transparent pixel.
pub(super) fn read_drawn(
    buffer: &Buffer,
    (_, origin): (usize, (usize, usize)),
    full: Rect,
) -> io::Result<(Arc<[u32]>, Rect)> {
    let width = full.width as usize;
    let mut strip = vec![0u32; width * TRIM_SCAN_ROWS.min(full.height as usize)];
    let mut found: Option<Rect> = None;
    let mut top = 0;
    while top < full.height as usize {
        let rows = TRIM_SCAN_ROWS.min(full.height as usize - top);
        let strip = &mut strip[..width * rows];
        read_buffer_rows(
            buffer,
            strip,
            (width, (origin.0, origin.1 + top)),
            0..rows,
            0..width,
        )?;
        if let Some(drawn) = drawn_bounds(strip, width, top as i32) {
            found = Some(found.map_or(drawn, |found| union_damage(found, drawn)));
        }
        top += rows;
    }
    drop(strip);
    let Some(bounds) = found else {
        let empty = Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        return Ok((Arc::from([0u32]), empty));
    };
    let mut pixels: Arc<[u32]> = vec![0u32; bounds.width as usize * bounds.height as usize].into();
    let target = Arc::get_mut(&mut pixels).expect("new pixels are unique");
    read_buffer_rows(
        buffer,
        target,
        (
            bounds.width as usize,
            (origin.0 + bounds.x as usize, origin.1 + bounds.y as usize),
        ),
        0..bounds.height as usize,
        0..bounds.width as usize,
    )?;
    Ok((pixels, bounds))
}

/// The bounding box of the non-zero pixels of `pixels` (`width` wide),
/// shifted down by `top` rows.
fn drawn_bounds(pixels: &[u32], width: usize, top: i32) -> Option<Rect> {
    let (mut left, mut right) = (usize::MAX, 0);
    let (mut first, mut last) = (None, 0);
    for (y, row) in pixels.chunks_exact(width.max(1)).enumerate() {
        let Some(start) = row.iter().position(|&pixel| pixel != 0) else {
            continue;
        };
        let end = row.iter().rposition(|&pixel| pixel != 0).unwrap_or(start);
        left = left.min(start);
        right = right.max(end + 1);
        first.get_or_insert(y);
        last = y;
    }
    let first = first?;
    Some(Rect {
        x: left as i32,
        y: top + first as i32,
        width: (right - left) as u32,
        height: (last - first + 1) as u32,
    })
}

/// Reads an SHM buffer through a `wp_viewport` source rectangle and destination
/// size, then crops to `crop` (the surface's window geometry).
/// Reads `buffer`, which its client drew rotated or flipped by `transform`
/// (`wl_output.transform`, 1..=7), the right way round: the `crop`
/// (`x, y, width, height`) of the surface it shows, whose size is
/// `surface_size`.
pub(super) fn read_transformed_shm(
    buffer: &Buffer,
    transform: u32,
    surface_size: (u32, u32),
    crop: (u32, u32, u32, u32),
) -> io::Result<Arc<[u32]>> {
    let raw_w = buffer.width as usize;
    let raw_h = buffer.height as usize;
    let mut raw = vec![0u32; raw_w * raw_h];
    read_buffer_rows(buffer, &mut raw, (raw_w, (0, 0)), 0..raw_h, 0..raw_w)?;
    let (width, height) = (surface_size.0 as usize, surface_size.1 as usize);
    let (crop_x, crop_y, crop_w, crop_h) = (
        crop.0 as usize,
        crop.1 as usize,
        crop.2 as usize,
        crop.3 as usize,
    );
    let mut out = vec![0u32; crop_w * crop_h];
    for y in 0..crop_h {
        for x in 0..crop_w {
            let (sx, sy) = (crop_x + x, crop_y + y);
            if sx >= width || sy >= height {
                continue;
            }
            let (bx, by) = match transform {
                1 => (sy, width - 1 - sx),
                2 => (width - 1 - sx, height - 1 - sy),
                3 => (height - 1 - sy, sx),
                4 => (width - 1 - sx, sy),
                5 => (sy, sx),
                6 => (sx, height - 1 - sy),
                7 => (height - 1 - sy, width - 1 - sx),
                _ => (sx, sy),
            };
            if bx < raw_w && by < raw_h {
                out[y * crop_w + x] = raw[by * raw_w + bx];
            }
        }
    }
    Ok(Arc::from(out))
}

pub(super) fn read_viewport_shm(
    buffer: &Buffer,
    src_fixed: (i32, i32, i32, i32),
    surface_size: (u32, u32),
    crop: Rect,
) -> io::Result<Arc<[u32]>> {
    let raw_w = buffer.width as usize;
    let raw_h = buffer.height as usize;
    let mut raw = vec![0u32; raw_w * raw_h];
    read_buffer_rows(buffer, &mut raw, (raw_w, (0, 0)), 0..raw_h, 0..raw_w)?;
    let (sx, sy, sw, sh) = (
        f64::from(src_fixed.0) / 256.0,
        f64::from(src_fixed.1) / 256.0,
        f64::from(src_fixed.2) / 256.0,
        f64::from(src_fixed.3) / 256.0,
    );
    let dst_w = crop.width as usize;
    let dst_h = crop.height as usize;
    let surf_w = f64::from(surface_size.0.max(1));
    let surf_h = f64::from(surface_size.1.max(1));
    let mut out = vec![0u32; dst_w * dst_h];
    for dy in 0..dst_h {
        let fy = (f64::from(crop.y + dy as i32) + 0.5) / surf_h;
        let by = (sy + fy * sh).floor().clamp(0.0, (raw_h - 1) as f64) as usize;
        let src_row = &raw[by * raw_w..(by + 1) * raw_w];
        let dst_row = &mut out[dy * dst_w..(dy + 1) * dst_w];
        for (dx, slot) in dst_row.iter_mut().enumerate() {
            let fx = (f64::from(crop.x + dx as i32) + 0.5) / surf_w;
            let bx = (sx + fx * sw).floor().clamp(0.0, (raw_w - 1) as f64) as usize;
            *slot = src_row[bx];
        }
    }
    Ok(Arc::from(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_sys::fs::FileExt;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// A surface whose last frames are still shown alternates two copies;
    /// each must catch up on exactly what it missed.
    #[test]
    fn a_recycled_copy_catches_up_with_the_client() {
        let (width, height) = (16u32, 12u32);
        let full = rect(0, 0, width, height);
        let len = (width * height) as usize;
        let file = crystal_sys::shm::memfd("recycled").unwrap();
        file.set_len(len as u64 * 4).unwrap();
        let buffer = Buffer {
            file: Arc::new(file),
            offset: 0,
            width,
            height,
            stride: width as usize * 4,
            size: len * 4,
            argb: true,
        };
        let shape = (width as usize, (0, 0));
        let mut client = vec![1u32; len];
        let write = |client: &[u32]| {
            let bytes: Vec<u8> = client.iter().flat_map(|p| p.to_ne_bytes()).collect();
            buffer.file.write_all_at(&bytes, 0).unwrap();
        };
        write(&client);
        let (mut pixels, mut history, mut spare) =
            read_whole(Some(&buffer), shape, full, Some(full), None, None, None).unwrap();
        let areas = [
            rect(0, 0, 16, 4),
            rect(3, 2, 6, 6),
            rect(3, 2, 6, 6),
            rect(5, 5, 11, 7),
            rect(0, 0, 1, 1),
            full,
            rect(2, 9, 4, 3),
        ];
        let mut reused = 0;
        for (step, area) in areas.into_iter().cycle().take(21).enumerate() {
            for y in area.y..area.y + area.height as i32 {
                for x in area.x..area.x + area.width as i32 {
                    client[(y * width as i32 + x) as usize] = step as u32 + 2;
                }
            }
            write(&client);
            // What the screen still shows, so it cannot be updated in place.
            let shown = Arc::clone(&pixels);
            reused += usize::from(spare.is_some());
            (pixels, history, spare) = read_whole(
                Some(&buffer),
                shape,
                full,
                Some(area),
                None,
                Some((pixels, history)),
                spare,
            )
            .unwrap();
            assert!(pixels[..] == client[..], "step {step}");
            drop(shown);
        }
        assert!(reused > 10);
    }

    /// A scrolled commit is read as the last one moved, both in place and
    /// into a recycled copy, among commits that did not scroll.
    #[test]
    fn a_scrolled_commit_matches_the_client() {
        let (width, height) = (24u32, 20u32);
        let full = rect(0, 0, width, height);
        let len = (width * height) as usize;
        let file = crystal_sys::shm::memfd("scrolled").unwrap();
        file.set_len(len as u64 * 4).unwrap();
        let buffer = Buffer {
            file: Arc::new(file),
            offset: 0,
            width,
            height,
            stride: width as usize * 4,
            size: len * 4,
            argb: true,
        };
        let shape = (width as usize, (0, 0));
        let mut client: Vec<u32> = (0..len as u32).collect();
        let write = |client: &[u32]| {
            let bytes: Vec<u8> = client.iter().flat_map(|p| p.to_ne_bytes()).collect();
            buffer.file.write_all_at(&bytes, 0).unwrap();
        };
        write(&client);
        let (mut pixels, mut history, mut spare) =
            read_whole(Some(&buffer), shape, full, Some(full), None, None, None).unwrap();
        let area = rect(3, 2, 18, 15);
        for step in 0..60u32 {
            let by = [(0, 2), (0, -3), (0, 0), (4, 0), (-1, -1), (0, 6)][step as usize % 6];
            let fill = |client: &mut [u32], part: Rect, value: u32| {
                for y in part.y..part.y + part.height as i32 {
                    for x in part.x..part.x + part.width as i32 {
                        client[(y * width as i32 + x) as usize] = value + (y * 64 + x) as u32;
                    }
                }
            };
            let value = (step + 1) * 10_000;
            let before = history.clone();
            // Something beside the area changed too.
            let mut changed = vec![rect(0, step as i32 % 20, 2, 1)];
            let scrolled = (by != (0, 0)).then(|| {
                let mut scrolled = ScrolledPixels {
                    area,
                    by,
                    changed: Vec::new(),
                    packed: None,
                };
                changed.extend(area.around(scrolled.target().unwrap()));
                changed.retain(|part| part.width > 0 && part.height > 0);
                scrolled.move_in(&mut client, width as usize);
                scrolled.changed = changed.clone();
                scrolled
            });
            for &part in &changed {
                fill(&mut client, part, value);
            }
            write(&client);
            let was_scrolled = scrolled.is_some();
            let damage = if was_scrolled { area } else { changed[0] };
            // Two in three frames are still shown when the next one comes.
            let shown = (step % 3 != 0).then(|| Arc::clone(&pixels));
            (pixels, history, spare) = read_whole(
                Some(&buffer),
                shape,
                full,
                Some(damage),
                scrolled,
                Some((pixels, history)),
                spare,
            )
            .unwrap();
            assert!(pixels[..] == client[..], "step {step}");
            // The damage covers what is beside the area, whatever was sent.
            let damage = history.since(&before).unwrap();
            assert_eq!(damage.intersect(changed[0]), Some(changed[0]));
            drop(shown);
        }
    }
}
