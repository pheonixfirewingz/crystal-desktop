//! SHM buffer reading, damage unioning, and transparent-surface trimming.

use super::Buffer;
use crate::desktop::DamageHistory;
use crystal_renderer::Rect;
use crystal_sys::fs::FileExt;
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

/// Reads rows `rows` of `buffer` (columns `columns`) from the client's pool
/// into `pixels` (`buffer.width` wide). Positioned reads only: peer memory is
/// never mapped.
/// Reads `rows` × `columns` of the `width`-wide crop of `buffer` that
/// starts at `origin` into `pixels`.
pub(super) fn read_buffer_rows(
    buffer: &Buffer,
    pixels: &mut [u32],
    (width, origin): (usize, (usize, usize)),
    rows: std::ops::Range<usize>,
    columns: std::ops::Range<usize>,
) -> io::Result<()> {
    let mut row = vec![0u8; columns.len() * 4];
    for y in rows {
        buffer.file.read_exact_at(
            &mut row,
            (buffer.offset + (y + origin.1) * buffer.stride + (columns.start + origin.0) * 4)
                as u64,
        )?;
        let destination = &mut pixels[y * width + columns.start..y * width + columns.end];
        for (pixel, bytes) in destination.iter_mut().zip(row.as_chunks::<4>().0) {
            *pixel = u32::from_ne_bytes(*bytes);
        }
    }
    Ok(())
}

/// A committed SHM pixel buffer paired with its damage history.
pub(super) type PixelFrame = (Arc<[u32]>, DamageHistory);

/// How long after a commit a surface still counts as drawing steadily: longer
/// than a blinking cursor or a seconds clock pauses.
const SPARE_LIFETIME: Duration = Duration::from_secs(3);

/// Largest SHM pixel buffer (in bytes) kept in the recycled spare cache.
/// Covers normal floating/tiled windows without hoarding 8–32 MiB maximized
/// or 4K spares while idle.
pub(super) const MAX_SPARE_BYTES: usize = 4 << 20;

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

/// Frees the spare pixels of surfaces that stopped drawing. Runs whenever the
/// client's thread is awake anyway: an idle desktop gets no wakeup for it.
pub(super) fn drop_unused_spares(spares: &mut HashMap<u32, SparePixels>, now: Instant) {
    spares.retain(|_, spare| now.duration_since(spare.last_commit) <= SPARE_LIFETIME);
}

/// Pixels, damage history, and optional recycled spare buffer of a committed
/// buffer kept whole: `full` is the cropped buffer. Without `shm` (a dma-buf)
/// only the damage is kept.
pub(super) fn read_whole(
    shm: Option<&Buffer>,
    read_shape: (usize, (usize, usize)),
    full: Rect,
    damaged: Option<Rect>,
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
    let keep_spare = len.saturating_mul(4) <= MAX_SPARE_BYTES;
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
            // If no other snapshot holds `old`, update it in place without
            // allocating or retaining a second full-size spare buffer.
            if let Some(target) = Arc::get_mut(&mut old) {
                read_buffer_rows(
                    buffer,
                    target,
                    read_shape,
                    rect.y as usize..(rect.y as usize + rect.height as usize),
                    rect.x as usize..(rect.x as usize + rect.width as usize),
                )?;
                return Ok((old, history.after(rect), None));
            }
            let mut pixels = if let Some((mut reused, spare_history)) =
                spare.take().filter(|(b, _)| b.len() == len)
                && let Some(target) = Arc::get_mut(&mut reused)
            {
                if rect != full {
                    match history.since(&spare_history) {
                        Some(missed) => {
                            if let Some(sync_rect) = missed.intersect(full) {
                                copy_rect(&old, full, target, full, sync_rect);
                            }
                        }
                        None => target.copy_from_slice(&old),
                    }
                }
                reused
            } else if rect == full {
                vec![0u32; len].into()
            } else {
                Arc::from(&old[..])
            };
            let target = Arc::get_mut(&mut pixels).expect("destination pixels are unique");
            read_buffer_rows(
                buffer,
                target,
                read_shape,
                rect.y as usize..(rect.y as usize + rect.height as usize),
                rect.x as usize..(rect.x as usize + rect.width as usize),
            )?;
            let next_history = history.after(rect);
            let next_spare = keep_spare.then_some((old, history));
            (pixels, next_history, next_spare)
        }
        // A commit without damage changes nothing visible.
        (Some(_), Some((old, history)), None) => (old, history, spare.filter(|_| keep_spare)),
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
