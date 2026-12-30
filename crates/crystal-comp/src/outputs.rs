//! Multiple screens: what each display is, where it sits on the desktop,
//! and at what scale.
//!
//! The desktop is one logical plane. The first head (index 0, the
//! primary: the main display) sits at the origin; the others continue it to the right, top-aligned, unless
//! the config places them. Each head has its own scale: a window keeps its
//! logical size when it moves between screens and is drawn at the scale of
//! each screen it shows on.
//!
//! Backends keep the pointer in *desktop units*: logical coordinates times
//! the primary head's scale. On a single screen those are its physical
//! pixels, as before multiple screens existed.

use crystal_renderer::Rect;

/// One display a backend drives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadInfo {
    /// Stable for as long as the display stays connected: the connector
    /// name on DRM (`HDMI-A-1`).
    pub name: String,
    /// The display's own name (EDID), for people; may be empty.
    pub description: String,
    /// The mode in physical pixels.
    pub size: (u32, u32),
    /// The picture's physical size in millimetres (0: unknown).
    pub mm: (u32, u32),
    pub refresh_mhz: u32,
    /// A built-in laptop panel.
    pub internal: bool,
}

impl HeadInfo {
    /// A display described only by its size (nested and offscreen heads).
    pub fn sized(name: &str, size: (u32, u32)) -> Self {
        Self {
            name: name.to_owned(),
            description: String::new(),
            size,
            mm: (0, 0),
            refresh_mhz: 60_000,
            internal: false,
        }
    }
}

/// A head placed on the desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedHead {
    pub info: HeadInfo,
    /// Scale in 1/120ths (`120` = 1.0×).
    pub scale_120: u32,
    /// Where it shows the desktop, in logical coordinates.
    pub logical: Rect,
}

impl PlacedHead {
    /// A logical point in this head's physical pixels.
    pub fn to_physical(&self, x: f64, y: f64) -> (f64, f64) {
        let scale = f64::from(self.scale_120) / 120.0;
        (
            (x - f64::from(self.logical.x)) * scale,
            (y - f64::from(self.logical.y)) * scale,
        )
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        contains(self.logical, x, y)
    }
}

/// Where one head goes, from the config: its logical top-left corner and
/// scale, either of which may be left to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    pub position: Option<(i32, i32)>,
    pub scale_120: Option<u32>,
}

/// The logical size of `physical` pixels at `scale_120` (rounded, never 0).
pub fn logical_size(physical: (u32, u32), scale_120: u32) -> (u32, u32) {
    let scale = u64::from(scale_120.max(120));
    if scale == 120 {
        return physical;
    }
    let side = |pixels: u32| ((u64::from(pixels) * 120 + scale / 2) / scale).max(1) as u32;
    (side(physical.0), side(physical.1))
}

/// The arrangement of every head on the desktop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub heads: Vec<PlacedHead>,
}

impl Layout {
    /// Places `heads` in order. `scale_120` gives each head's scale when
    /// its placement leaves it open; a head without a position goes right
    /// of the ones before it, top-aligned. The primary always sits at the
    /// origin, and a head that would overlap an earlier one is moved right
    /// of everything.
    pub fn arrange(
        heads: &[HeadInfo],
        placements: &[Placement],
        mut scale_120: impl FnMut(&HeadInfo) -> u32,
    ) -> Self {
        let mut placed: Vec<PlacedHead> = Vec::with_capacity(heads.len());
        for (index, info) in heads.iter().enumerate() {
            let placement = placements.get(index).copied().unwrap_or_default();
            let scale = placement
                .scale_120
                .unwrap_or_else(|| scale_120(info))
                .clamp(120, 480);
            let (width, height) = logical_size(info.size, scale);
            let right_of_all = || {
                let x = placed
                    .iter()
                    .map(|head| head.logical.x + head.logical.width as i32)
                    .max()
                    .unwrap_or(0);
                (x, 0)
            };
            let (x, y) = if index == 0 {
                (0, 0)
            } else {
                placement.position.unwrap_or_else(right_of_all)
            };
            let mut logical = Rect {
                x,
                y,
                width,
                height,
            };
            if placed.iter().any(|head| overlaps(head.logical, logical)) {
                (logical.x, logical.y) = right_of_all();
            }
            placed.push(PlacedHead {
                info: info.clone(),
                scale_120: scale,
                logical,
            });
        }
        Self { heads: placed }
    }

    pub fn primary(&self) -> Option<&PlacedHead> {
        self.heads.first()
    }

    /// The head showing logical point `(x, y)`.
    pub fn head_at(&self, x: f64, y: f64) -> Option<usize> {
        self.heads.iter().position(|head| head.contains(x, y))
    }

    /// The head nearest to `(x, y)`: the one showing it, else the one
    /// with the closest edge.
    pub fn nearest_head(&self, x: f64, y: f64) -> Option<usize> {
        self.head_at(x, y).or_else(|| {
            self.heads
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    distance(a.logical, x, y).total_cmp(&distance(b.logical, x, y))
                })
                .map(|(index, _)| index)
        })
    }

    /// The head most of `rect` (logical) shows on; the nearest head to
    /// its centre when it is on none.
    pub fn head_for_rect(&self, rect: Rect) -> Option<usize> {
        let best = self
            .heads
            .iter()
            .enumerate()
            .map(|(index, head)| (index, overlap_area(head.logical, rect)))
            .filter(|&(_, area)| area > 0)
            .max_by_key(|&(index, area)| (area, std::cmp::Reverse(index)))
            .map(|(index, _)| index);
        best.or_else(|| {
            self.nearest_head(
                f64::from(rect.x) + f64::from(rect.width) / 2.0,
                f64::from(rect.y) + f64::from(rect.height) / 2.0,
            )
        })
    }

    /// Every head's area in desktop units (logical times the primary's
    /// scale), for the backend to keep the pointer on some screen.
    pub fn desktop_rects(&self) -> Vec<Rect> {
        let primary = self.primary().map_or(120, |head| head.scale_120);
        self.heads
            .iter()
            .map(|head| scale_rect(head.logical, primary))
            .collect()
    }

    /// The logical box around every head.
    pub fn bounds(&self) -> Rect {
        let mut heads = self.heads.iter().map(|head| head.logical);
        let Some(first) = heads.next() else {
            return Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            };
        };
        heads.fold(first, |bounds, rect| {
            let left = bounds.x.min(rect.x);
            let top = bounds.y.min(rect.y);
            let right = (bounds.x + bounds.width as i32).max(rect.x + rect.width as i32);
            let bottom = (bounds.y + bounds.height as i32).max(rect.y + rect.height as i32);
            Rect {
                x: left,
                y: top,
                width: (right - left) as u32,
                height: (bottom - top) as u32,
            }
        })
    }
}

/// Where a point on a display at `from` is once the display is at `to`:
/// the same place on it. `None` when the point is not on it.
pub fn follow_rect(from: Rect, to: Rect, (x, y): (f64, f64)) -> Option<(f64, f64)> {
    if !contains(from, x, y) {
        return None;
    }
    let along = |value: f64, from: i32, length: u32, to: i32, to_length: u32| {
        f64::from(to) + (value - f64::from(from)) * f64::from(to_length) / f64::from(length)
    };
    Some((
        along(x, from.x, from.width, to.x, to.width),
        along(y, from.y, from.height, to.y, to.height),
    ))
}

/// `rect` (logical) times `scale_120`, covering every pixel it touches.
pub fn scale_rect(rect: Rect, scale_120: u32) -> Rect {
    if scale_120 == 120 {
        return rect;
    }
    let scale = i64::from(scale_120);
    let left = (i64::from(rect.x) * scale).div_euclid(120);
    let top = (i64::from(rect.y) * scale).div_euclid(120);
    let right = ((i64::from(rect.x) + i64::from(rect.width)) * scale + 119).div_euclid(120);
    let bottom = ((i64::from(rect.y) + i64::from(rect.height)) * scale + 119).div_euclid(120);
    Rect {
        x: left as i32,
        y: top as i32,
        width: (right - left).max(0) as u32,
        height: (bottom - top).max(0) as u32,
    }
}

fn contains(rect: Rect, x: f64, y: f64) -> bool {
    x >= f64::from(rect.x)
        && y >= f64::from(rect.y)
        && x < f64::from(rect.x) + f64::from(rect.width)
        && y < f64::from(rect.y) + f64::from(rect.height)
}

fn overlap_area(a: Rect, b: Rect) -> u64 {
    let width = (a.x + a.width as i32).min(b.x + b.width as i32) - a.x.max(b.x);
    let height = (a.y + a.height as i32).min(b.y + b.height as i32) - a.y.max(b.y);
    if width <= 0 || height <= 0 {
        0
    } else {
        width as u64 * height as u64
    }
}

fn overlaps(a: Rect, b: Rect) -> bool {
    overlap_area(a, b) > 0
}

fn distance(rect: Rect, x: f64, y: f64) -> f64 {
    let dx = (f64::from(rect.x) - x)
        .max(x - f64::from(rect.x + rect.width as i32))
        .max(0.0);
    let dy = (f64::from(rect.y) - y)
        .max(y - f64::from(rect.y + rect.height as i32))
        .max(0.0);
    dx.hypot(dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laptop() -> HeadInfo {
        HeadInfo {
            internal: true,
            mm: (344, 194),
            ..HeadInfo::sized("eDP-1", (1920, 1080))
        }
    }

    fn monitor_4k() -> HeadInfo {
        HeadInfo {
            mm: (649, 369),
            ..HeadInfo::sized("HDMI-A-1", (3840, 2160))
        }
    }

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_second_screen_continues_the_desktop_to_the_right() {
        let layout = Layout::arrange(&[laptop(), monitor_4k()], &[], |head| {
            if head.size.0 >= 3840 { 240 } else { 120 }
        });
        assert_eq!(layout.heads[0].logical, rect(0, 0, 1920, 1080));
        // 3840×2160 at 200% is 1920×1080 logical.
        assert_eq!(layout.heads[1].logical, rect(1920, 0, 1920, 1080));
        assert_eq!(layout.bounds(), rect(0, 0, 3840, 1080));
        assert_eq!(layout.head_at(1919.5, 10.0), Some(0));
        assert_eq!(layout.head_at(1920.0, 10.0), Some(1));
        assert_eq!(layout.head_at(4000.0, 10.0), None);
        assert_eq!(layout.nearest_head(4000.0, 10.0), Some(1));
        // The pointer's units are the primary's pixels (100%).
        assert_eq!(
            layout.desktop_rects(),
            [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)]
        );
        // A logical point on the 4K screen in its own pixels.
        assert_eq!(layout.heads[1].to_physical(1930.0, 5.0), (20.0, 10.0));
    }

    #[test]
    fn placements_choose_position_and_scale_but_never_overlap() {
        let placements = [
            Placement::default(),
            Placement {
                position: Some((-100, 0)),
                scale_120: Some(180),
            },
        ];
        let layout = Layout::arrange(&[laptop(), monitor_4k()], &placements, |_| 120);
        // 150%: 2560×1440 logical; overlapping the primary, so moved right.
        assert_eq!(layout.heads[1].scale_120, 180);
        assert_eq!(layout.heads[1].logical, rect(1920, 0, 2560, 1440));
        let above = [
            Placement::default(),
            Placement {
                position: Some((0, -1440)),
                scale_120: Some(180),
            },
        ];
        let layout = Layout::arrange(&[laptop(), monitor_4k()], &above, |_| 120);
        assert_eq!(layout.heads[1].logical, rect(0, -1440, 2560, 1440));
        assert_eq!(layout.bounds(), rect(0, -1440, 2560, 2520));
    }

    #[test]
    fn the_pointer_keeps_its_place_on_a_display_that_moved() {
        let (from, to) = (rect(1920, 0, 1920, 1080), rect(0, 0, 3840, 2160));
        assert_eq!(follow_rect(from, to, (2020.0, 50.0)), Some((200.0, 100.0)));
        assert_eq!(follow_rect(from, to, (100.0, 50.0)), None);
        assert_eq!(follow_rect(rect(0, 0, 0, 0), to, (0.0, 0.0)), None);
    }

    #[test]
    fn windows_belong_to_the_screen_showing_most_of_them() {
        let layout = Layout::arrange(&[laptop(), monitor_4k()], &[], |_| 120);
        assert_eq!(layout.head_for_rect(rect(1800, 100, 400, 300)), Some(1));
        assert_eq!(layout.head_for_rect(rect(1700, 100, 400, 300)), Some(0));
        // Off every screen: the nearest one.
        assert_eq!(layout.head_for_rect(rect(-900, 100, 400, 300)), Some(0));
        assert_eq!(Layout::default().head_for_rect(rect(0, 0, 1, 1)), None);
    }

    #[test]
    fn desktop_units_follow_the_primary_scale() {
        let layout = Layout::arrange(&[monitor_4k(), laptop()], &[], |head| {
            if head.size.0 >= 3840 { 240 } else { 120 }
        });
        // Primary at 200%: the laptop's logical 1920×1080 at x 1920 is
        // 3840×2160 desktop units at x 3840.
        assert_eq!(
            layout.desktop_rects(),
            [rect(0, 0, 3840, 2160), rect(3840, 0, 3840, 2160)]
        );
        assert_eq!(scale_rect(rect(-3, 1, 3, 3), 150), rect(-4, 1, 4, 4));
        assert_eq!(logical_size((2560, 1600), 180), (1707, 1067));
    }
}
