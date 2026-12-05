//! The cache of recent live blurs.

use crate::{Rect, glass};
use std::collections::HashMap;

pub(crate) const MAX_BLUR_CACHE_ENTRIES: usize = 16;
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

    /// The part of live glass `region` (at `radius`) to redraw when the
    /// pixels beneath it changed inside `changed`: `changed` grown by how
    /// far the blur spreads a change, aligned to the reduced-scale grid,
    /// within `region`. Redrawing it from the layers beneath and calling
    /// [`crate::Canvas::glass_backdrop`] with it as the clip gives the same pixels
    /// as recomposing the whole region.
    #[must_use]
    pub fn live_area(region: Rect, radius: u32, changed: Rect) -> Option<Rect> {
        let (_, reach) = glass::live_grid(radius);
        let grown = Rect {
            x: changed.x - reach as i32,
            y: changed.y - reach as i32,
            width: changed.width + 2 * reach,
            height: changed.height + 2 * reach,
        };
        Self::align_live(region, radius, grown)
    }

    /// `rect` within live glass `region`, grown outward to whole blocks of
    /// its reduced-scale grid.
    #[must_use]
    pub fn align_live(region: Rect, radius: u32, rect: Rect) -> Option<Rect> {
        let (factor, _) = glass::live_grid(radius);
        let inside = rect.intersect(region)?;
        let factor = factor as i32;
        let (x0, y0) = (inside.x - region.x, inside.y - region.y);
        let (x1, y1) = (x0 + inside.width as i32, y0 + inside.height as i32);
        let down = |value: i32| value.div_euclid(factor) * factor;
        let up = |value: i32, limit: u32| {
            ((value + factor - 1).div_euclid(factor) * factor).min(limit as i32)
        };
        let (x0, y0) = (down(x0), down(y0));
        let (x1, y1) = (up(x1, region.width), up(y1, region.height));
        Some(Rect {
            x: region.x + x0,
            y: region.y + y0,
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
        self.frame_start = self.tick;
    }
}
