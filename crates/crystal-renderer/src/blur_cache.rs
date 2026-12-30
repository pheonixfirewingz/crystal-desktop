//! The cache of recent live blurs.

use crate::{Rect, glass};
use std::collections::HashMap;

pub(crate) const MAX_BLUR_CACHE_ENTRIES: usize = 8;
/// Entries a frame may add beyond [`MAX_BLUR_CACHE_ENTRIES`] before the
/// cache is cleared outright (callers that never call
/// [`BlurCache::end_frame`]).
pub(crate) const HARD_BLUR_CACHE_ENTRIES: usize = 64;

/// Recent live blurs, kept at their reduced scale, plus the scratch the
/// blur passes reuse so a frame allocates nothing once warm.
#[derive(Default)]
pub struct BlurCache {
    pub(crate) entries: HashMap<(i32, i32, u32, u32, u32), glass::SmallBlur>,
    pub(crate) hits: u64,
    pub(crate) partial_updates: u64,
    /// Counts blur uses; entries remember theirs for least-recently-used
    /// eviction, and uses at or after `frame_start` belong to this frame.
    pub(crate) tick: u64,
    pub(crate) frame_start: u64,
    pub(crate) scratch: Vec<u32>,
    pub(crate) window: Vec<u32>,
    pub(crate) columns: Vec<glass::Tap>,
    pub(crate) lines: glass::RowLines,
}

impl std::fmt::Debug for BlurCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlurCache")
            .field("entries", &self.entries.len())
            .field("hits", &self.hits)
            .field("partial_updates", &self.partial_updates)
            .finish()
    }
}

impl BlurCache {
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Glass regions updated only where damage touched them.
    #[must_use]
    pub fn partial_updates(&self) -> u64 {
        self.partial_updates
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Drops all cached blurs and releases every scratch allocation (used when
    /// the output is blanked, lid-closed, or inactive).
    pub fn release_memory(&mut self) {
        self.entries = HashMap::new();
        self.scratch = Vec::new();
        self.window = Vec::new();
        self.columns = Vec::new();
        self.lines = glass::RowLines::default();
    }

    /// The part of live glass `region` (at `radius`) to redraw when the
    /// pixels beneath it changed inside `changed`: `changed` grown by how
    /// far the blur spreads a change, aligned to the reduced-scale grid,
    /// within `region`. Redrawing it from the layers beneath and calling
    /// [`crate::Canvas::glass_backdrop`] with it as the clip gives the same pixels
    /// as recomposing the whole region.
    #[must_use]
    pub fn live_area(region: Rect, radius: u32, changed: Rect) -> Option<Rect> {
        let (_, reach) = glass::live_grid(radius);
        let reach = i64::from(reach);
        let gx0 = i64::from(changed.x) - reach;
        let gy0 = i64::from(changed.y) - reach;
        let gx1 = i64::from(changed.x) + i64::from(changed.width) + reach;
        let gy1 = i64::from(changed.y) + i64::from(changed.height) + reach;
        Self::align_live_bounds(region, radius, gx0, gy0, gx1, gy1)
    }

    /// `rect` within live glass `region`, grown outward to whole blocks of
    /// its reduced-scale grid.
    #[must_use]
    pub fn align_live(region: Rect, radius: u32, rect: Rect) -> Option<Rect> {
        let x0 = i64::from(rect.x);
        let y0 = i64::from(rect.y);
        Self::align_live_bounds(
            region,
            radius,
            x0,
            y0,
            x0 + i64::from(rect.width),
            y0 + i64::from(rect.height),
        )
    }

    fn align_live_bounds(
        region: Rect,
        radius: u32,
        gx0: i64,
        gy0: i64,
        gx1: i64,
        gy1: i64,
    ) -> Option<Rect> {
        let (factor, _) = glass::live_grid(radius);
        let rx0 = i64::from(region.x);
        let ry0 = i64::from(region.y);
        let rx1 = rx0 + i64::from(region.width);
        let ry1 = ry0 + i64::from(region.height);
        let ix0 = rx0.max(gx0);
        let iy0 = ry0.max(gy0);
        let ix1 = rx1.min(gx1);
        let iy1 = ry1.min(gy1);
        if ix1 <= ix0 || iy1 <= iy0 {
            return None;
        }
        let factor = i64::from(factor);
        let down = |value: i64| value.div_euclid(factor) * factor;
        let up = |value: i64, limit: u32| {
            ((value + factor - 1).div_euclid(factor) * factor).min(i64::from(limit))
        };
        let (x0, y0) = (down(ix0 - rx0), down(iy0 - ry0));
        let (x1, y1) = (up(ix1 - rx0, region.width), up(iy1 - ry0, region.height));
        let x = i32::try_from(rx0 + x0).ok()?;
        let y = i32::try_from(ry0 + y0).ok()?;
        Some(Rect {
            x,
            y,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    }

    /// Whether [`crate::Canvas::glass_backdrop`] can update `rect` (clipped to the
    /// canvas) at `radius` from the cache where damage touches it, instead
    /// of recomposing it whole. True while the cache holds the region's
    /// source as of the last frame.
    #[must_use]
    pub fn holds_glass(&self, rect: Rect, radius: u32) -> bool {
        self.entries
            .get(&(rect.x, rect.y, rect.width, rect.height, radius))
            .is_some_and(glass::SmallBlur::is_glass)
    }

    /// Ends a frame that composed `damage`. Drops entries whose region was
    /// damaged but not blurred again (drawn from another source this frame,
    /// so their source is stale), then keeps the most recently used entries
    /// (up to 16).
    pub fn end_frame(&mut self, damage: &[Rect]) {
        let frame_start = self.frame_start;
        self.entries.retain(|&(x, y, width, height, _), entry| {
            let region = Rect {
                x,
                y,
                width,
                height,
            };
            entry.last_used >= frame_start
                || !damage.iter().any(|rect| rect.intersect(region).is_some())
        });
        while self.entries.len() > MAX_BLUR_CACHE_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key);
            if let Some(key) = oldest {
                self.entries.remove(&key);
            }
        }
        // Release oversized scratch buffers once live blur is no longer active.
        if self.tick == frame_start {
            const MAX_IDLE_SCRATCH: usize = 64 * 1024;
            if self.scratch.capacity() > MAX_IDLE_SCRATCH {
                self.scratch = Vec::new();
            }
            if self.window.capacity() > MAX_IDLE_SCRATCH {
                self.window = Vec::new();
            }
        }
        self.frame_start = self.tick;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_area_survives_extreme_client_damage_rects() {
        let region = Rect {
            x: 100,
            y: 200,
            width: 400,
            height: 300,
        };
        let full_damage = Rect {
            x: 0,
            y: 0,
            width: u32::MAX,
            height: u32::MAX,
        };
        assert_eq!(BlurCache::live_area(region, 28, full_damage), Some(region));

        let min_damage = Rect {
            x: i32::MIN,
            y: i32::MIN,
            width: 100,
            height: 100,
        };
        assert_eq!(BlurCache::live_area(region, 28, min_damage), None);

        let max_damage = Rect {
            x: i32::MAX,
            y: i32::MAX,
            width: u32::MAX,
            height: u32::MAX,
        };
        assert_eq!(BlurCache::live_area(region, 28, max_damage), None);
    }
}
