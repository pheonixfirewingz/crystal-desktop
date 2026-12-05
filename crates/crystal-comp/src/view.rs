//! What the screen shows of the composed frame: the magnifier (full-screen
//! zoom or a lens) and the colour filter (Refract › Accessibility).
//!
//! Windows are composed at their own size as always. While a view is on,
//! composition goes into one extra buffer (the scene) and a last pass
//! copies the changed part to the screen, enlarged and filtered, so moving
//! the view recomposes nothing. With the view off neither the buffer nor
//! the pass exists. Captures read the scene.
//!
//! Every enlargement keeps the point under the pointer in place, so input
//! needs no mapping: the full-screen view reaches each screen edge as the
//! pointer does, and the lens is centred on the pointer.

use crystal_config::Config;
use crystal_renderer::Rect;
use crystal_renderer::color::ColorFilter;

/// How the magnifier shows its enlargement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MagnifierMode {
    #[default]
    Off,
    FullScreen,
    Lens,
}

/// The magnifier's mode and factor: from the settings, then changed by the
/// zoom shortcuts for the session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Magnifier {
    configured: (MagnifierMode, f64),
    mode: MagnifierMode,
    zoom: f64,
}

impl Default for Magnifier {
    fn default() -> Self {
        let zoom = crystal_config::magnification("");
        Self {
            configured: (MagnifierMode::Off, zoom),
            mode: MagnifierMode::Off,
            zoom,
        }
    }
}

impl Magnifier {
    /// Follows the settings when they changed; other config changes leave
    /// a zoom made with the shortcuts alone.
    pub fn configure(&mut self, config: &Config) {
        let mode = match config.preference("magnifier", "Off") {
            "Full screen" => MagnifierMode::FullScreen,
            "Lens" => MagnifierMode::Lens,
            _ => MagnifierMode::Off,
        };
        let zoom = crystal_config::magnification(config.preference("magnification", "2×"));
        if self.configured != (mode, zoom) {
            self.configured = (mode, zoom);
            (self.mode, self.zoom) = self.configured;
        }
    }

    /// One step in or out along the settings' factors. Zooming in from off
    /// starts at the smallest one; zooming out from there turns it off.
    pub fn step(&mut self, zoom_in: bool) {
        let levels = crystal_config::MAGNIFICATION_CHOICES.map(crystal_config::magnification);
        if self.mode == MagnifierMode::Off {
            if zoom_in {
                self.mode = match self.configured.0 {
                    MagnifierMode::Off => MagnifierMode::FullScreen,
                    mode => mode,
                };
                self.zoom = levels[0];
            }
            return;
        }
        let next = if zoom_in {
            levels.into_iter().find(|level| *level > self.zoom)
        } else {
            levels.into_iter().rev().find(|level| *level < self.zoom)
        };
        match next {
            Some(level) => self.zoom = level,
            None if !zoom_in => self.mode = MagnifierMode::Off,
            None => {}
        }
    }

    pub fn mode(&self) -> MagnifierMode {
        self.mode
    }

    /// The enlargement, 1 when off.
    pub fn zoom(&self) -> f64 {
        match self.mode {
            MagnifierMode::Off => 1.0,
            _ => self.zoom,
        }
    }
}

/// What one frame shows of the scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenView {
    /// Enlargement; 1 is none.
    pub zoom: f32,
    /// Scene position shown at the output's origin: output pixel `p` shows
    /// `origin + p / zoom`.
    pub origin: (f32, f32),
    /// Only this part of the output is enlarged.
    pub lens: Option<Lens>,
    pub filter: ColorFilter,
}

/// The lens on the output, with its frame drawn inside `rect`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    pub rect: Rect,
    pub border: u32,
    /// `0xRRGGBB`.
    pub color: u32,
}

impl Default for ScreenView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            origin: (0.0, 0.0),
            lens: None,
            filter: ColorFilter::Off,
        }
    }
}

impl ScreenView {
    /// The view of an output of `size` with the pointer at `pointer`.
    /// `scale` is the output scale and `accent` frames the lens.
    pub fn new(
        magnifier: &Magnifier,
        filter: ColorFilter,
        pointer: (f64, f64),
        size: (u32, u32),
        scale: f32,
        accent: u32,
    ) -> Self {
        let zoom = magnifier.zoom();
        if zoom <= 1.0 {
            return Self {
                filter,
                ..Self::default()
            };
        }
        let inside = |value: f64, length: u32| value.clamp(0.0, f64::from(length.max(1) - 1));
        let (x, y) = (inside(pointer.0, size.0), inside(pointer.1, size.1));
        let keep = 1.0 - 1.0 / zoom;
        let lens = (magnifier.mode() == MagnifierMode::Lens).then(|| {
            let length = |logical: f32, output: u32| {
                ((logical * scale).round() as u32).clamp(1, (output / 2).max(1))
            };
            let (width, height) = (length(480.0, size.0), length(300.0, size.1));
            Lens {
                rect: Rect {
                    x: x as i32 - width as i32 / 2,
                    y: y as i32 - height as i32 / 2,
                    width,
                    height,
                },
                border: (2.0 * scale).round().max(1.0) as u32,
                color: accent & 0xff_ffff,
            }
        });
        Self {
            zoom: zoom as f32,
            origin: ((x * keep) as f32, (y * keep) as f32),
            lens,
            filter,
        }
    }

    /// The screen shows the scene as it is.
    pub fn is_identity(&self) -> bool {
        self.zoom <= 1.0 && self.filter == ColorFilter::Off
    }

    /// The enlarged part of an output of `size`.
    fn region(&self, size: (u32, u32)) -> Option<Rect> {
        let full = full(size);
        (self.zoom > 1.0)
            .then(|| {
                self.lens
                    .map_or(Some(full), |lens| lens.rect.intersect(full))
            })
            .flatten()
    }

    /// The output pixels that change when the scene changes in `damage`.
    pub fn output_damage(&self, damage: &[Rect], size: (u32, u32)) -> Vec<Rect> {
        let Some(region) = self.region(size) else {
            return damage.to_vec();
        };
        let mut output = Vec::with_capacity(damage.len() * 2);
        for rect in damage {
            if self.lens.is_some() {
                output.push(*rect);
            }
            // One pixel around, which the interpolation reads.
            let map = |value: i32, origin: f32| (value as f32 - origin) * self.zoom;
            let left = map(rect.x - 1, self.origin.0).floor() as i32;
            let top = map(rect.y - 1, self.origin.1).floor() as i32;
            let right = map(rect.x + rect.width as i32 + 1, self.origin.0).ceil() as i32;
            let bottom = map(rect.y + rect.height as i32 + 1, self.origin.1).ceil() as i32;
            let mapped = Rect {
                x: left,
                y: top,
                width: (right - left).max(0) as u32,
                height: (bottom - top).max(0) as u32,
            };
            output.extend(mapped.intersect(region));
        }
        output
    }

    /// The output pixels that change when `old` becomes this view over an
    /// unchanged scene.
    pub fn change_damage(&self, old: &Self, size: (u32, u32)) -> Vec<Rect> {
        if self == old {
            return Vec::new();
        }
        let full = full(size);
        if self.filter == old.filter
            && let (Some(new), Some(old)) = (self.lens, old.lens)
        {
            return [new.rect, old.rect]
                .into_iter()
                .filter_map(|rect| rect.intersect(full))
                .collect();
        }
        vec![full]
    }

    /// Draws `damage` of the output into `pixels` from `scene`, both of
    /// `size`.
    pub fn draw(&self, scene: &[u32], pixels: &mut [u32], size: (u32, u32), damage: &[Rect]) {
        let stride = size.0 as usize;
        let full = full(size);
        let region = self.region(size);
        for rect in damage {
            let Some(rect) = rect.intersect(full) else {
                continue;
            };
            let zoomed = region.and_then(|region| region.intersect(rect));
            for y in rect.y as usize..rect.y as usize + rect.height as usize {
                let line = y * stride + rect.x as usize;
                let width = rect.width as usize;
                let row = &mut pixels[line..line + width];
                if zoomed != Some(rect) {
                    row.copy_from_slice(&scene[line..line + width]);
                }
                if let Some(part) = zoomed
                    && (part.y..part.y + part.height as i32).contains(&(y as i32))
                {
                    let start = (part.x - rect.x) as usize;
                    let row = &mut row[start..start + part.width as usize];
                    self.draw_row(scene, row, size, part.x, y as i32);
                }
                self.filter.apply(row);
            }
        }
    }

    /// One enlarged row of the output, from column `x` on, interpolated
    /// between scene pixels.
    fn draw_row(&self, scene: &[u32], row: &mut [u32], size: (u32, u32), x: i32, y: i32) {
        // Sample positions in 2^-32 scene pixels from pixel centres. They
        // depend on the output pixel alone, not on where a redraw starts.
        const ONE: f64 = (1u64 << 32) as f64;
        let stride = size.0 as usize;
        let zoom = f64::from(self.zoom);
        let step = (ONE / zoom).round() as i64;
        let position = |p: i32, origin: f32| {
            ((f64::from(origin) + 0.5 / zoom - 0.5) * ONE).round() as i64 + i64::from(p) * step
        };
        let split = |position: i64, length: u32| {
            let last = i64::from(length) - 1;
            let position = position.clamp(0, last << 32);
            let first = position >> 32;
            let next = (first + 1).min(last);
            (
                first as usize,
                next as usize,
                ((position >> 24) & 255) as u32,
            )
        };
        let (top, bottom, down) = split(position(y, self.origin.1), size.1);
        let top = &scene[top * stride..(top + 1) * stride];
        let bottom = &scene[bottom * stride..(bottom + 1) * stride];
        let mut at = position(x, self.origin.0);
        for pixel in row.iter_mut() {
            let (left, right, across) = split(at, size.0);
            *pixel = lerp(
                lerp(top[left], top[right], across),
                lerp(bottom[left], bottom[right], across),
                down,
            );
            at += step;
        }
        let Some(lens) = self.lens else {
            return;
        };
        let border = lens.border as i32;
        let in_rows =
            y < lens.rect.y + border || y >= lens.rect.y + lens.rect.height as i32 - border;
        for (index, pixel) in row.iter_mut().enumerate() {
            let column = x + index as i32;
            if in_rows
                || column < lens.rect.x + border
                || column >= lens.rect.x + lens.rect.width as i32 - border
            {
                *pixel = 0xff00_0000 | lens.color;
            }
        }
    }
}

/// `a` towards `b` by `weight`/256, per channel.
fn lerp(a: u32, b: u32, weight: u32) -> u32 {
    if a == b || weight == 0 {
        return a;
    }
    let mix = |a: u32, b: u32| ((a * (256 - weight) + b * weight) >> 8) & 0x00ff_00ff;
    mix(a & 0x00ff_00ff, b & 0x00ff_00ff)
        | (mix((a >> 8) & 0x00ff_00ff, (b >> 8) & 0x00ff_00ff) << 8)
}

fn full(size: (u32, u32)) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: size.0,
        height: size.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (64, 48);

    fn magnifier(mode: &str, zoom: &str) -> Magnifier {
        let mut config = Config::default();
        config.preferences.insert("magnifier".into(), mode.into());
        config
            .preferences
            .insert("magnification".into(), zoom.into());
        let mut magnifier = Magnifier::default();
        magnifier.configure(&config);
        magnifier
    }

    fn view(mode: &str, zoom: &str, pointer: (f64, f64)) -> ScreenView {
        ScreenView::new(
            &magnifier(mode, zoom),
            ColorFilter::Off,
            pointer,
            SIZE,
            0.05,
            0xff12_3456,
        )
    }

    /// Every pixel its own colour.
    fn scene() -> Vec<u32> {
        (0..SIZE.0 * SIZE.1)
            .map(|i| 0xff00_0000 | ((i % SIZE.0) << 18) | ((i / SIZE.0) << 10))
            .collect()
    }

    fn drawn(view: &ScreenView, scene: &[u32], damage: &[Rect]) -> Vec<u32> {
        let mut pixels = vec![0; scene.len()];
        view.draw(scene, &mut pixels, SIZE, damage);
        pixels
    }

    #[test]
    fn zoom_steps_walk_the_factors_and_settings_win_when_they_change() {
        let mut off = Magnifier::default();
        off.step(false);
        assert_eq!(off.zoom(), 1.0);
        for expected in [1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 8.0] {
            off.step(true);
            assert_eq!(
                (off.mode(), off.zoom()),
                (MagnifierMode::FullScreen, expected)
            );
        }
        // An unrelated config change keeps the zoom.
        off.configure(&Config::default());
        assert_eq!(off.zoom(), 8.0);
        for _ in 0..6 {
            off.step(false);
        }
        assert_eq!(off.mode(), MagnifierMode::Off);

        let mut lens = magnifier("Lens", "3×");
        assert_eq!((lens.mode(), lens.zoom()), (MagnifierMode::Lens, 3.0));
        for _ in 0..3 {
            lens.step(false);
        }
        assert_eq!(lens.zoom(), 1.0);
        lens.step(true);
        assert_eq!(lens.mode(), MagnifierMode::Lens);
    }

    #[test]
    fn the_point_under_the_pointer_stays_and_every_edge_is_reachable() {
        let scene = scene();
        let all = [full(SIZE)];
        for (x, y) in [(0, 0), (63, 47), (20, 30), (0, 47)] {
            let view = view("Full screen", "4×", (f64::from(x), f64::from(y)));
            let at = (y * SIZE.0 + x) as usize;
            let shown = drawn(&view, &scene, &all)[at];
            let near =
                |shift: u32| ((shown >> shift) & 255).abs_diff((scene[at] >> shift) & 255) <= 4;
            assert!(near(16) && near(8), "{x},{y}: {shown:08x}");
        }
    }

    #[test]
    fn only_the_lens_is_enlarged() {
        let scene = scene();
        let view = view("Lens", "2×", (32.0, 24.0));
        let lens = view.lens.unwrap();
        let pixels = drawn(&view, &scene, &[full(SIZE)]);
        for y in 0..SIZE.1 as i32 {
            for x in 0..SIZE.0 as i32 {
                let at = y as usize * SIZE.0 as usize + x as usize;
                let inside = Rect {
                    x,
                    y,
                    width: 1,
                    height: 1,
                }
                .intersect(lens.rect)
                .is_some();
                if !inside {
                    assert_eq!(pixels[at], scene[at]);
                } else if x == lens.rect.x || y == lens.rect.y {
                    assert_eq!(pixels[at], 0xff12_3456, "the frame");
                }
            }
        }
    }

    /// Redrawing only the mapped damage gives the same screen as redrawing
    /// everything.
    #[test]
    fn mapped_damage_covers_every_changed_pixel() {
        let before = scene();
        let mut after = before.clone();
        let damage = Rect {
            x: 29,
            y: 20,
            width: 5,
            height: 3,
        };
        for y in damage.y as u32..damage.y as u32 + damage.height {
            for x in damage.x as u32..damage.x as u32 + damage.width {
                after[(y * SIZE.0 + x) as usize] = 0xffff_ffff;
            }
        }
        let all = [full(SIZE)];
        for mode in ["Off", "Full screen", "Lens"] {
            for zoom in crystal_config::MAGNIFICATION_CHOICES {
                for pointer in [(32.0, 24.0), (25.5, 18.25)] {
                    let view = view(mode, zoom, pointer);
                    let mut pixels = drawn(&view, &before, &all);
                    let part = view.output_damage(&[damage], SIZE);
                    view.draw(&after, &mut pixels, SIZE, &part);
                    assert!(
                        pixels == drawn(&view, &after, &all),
                        "{mode} {zoom} {pointer:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn moving_the_lens_redraws_only_where_it_was_and_is() {
        let scene = scene();
        let (old, new) = (
            view("Lens", "2×", (20.0, 20.0)),
            view("Lens", "2×", (50.0, 30.0)),
        );
        let damage = new.change_damage(&old, SIZE);
        assert_eq!(damage.len(), 2);
        let mut pixels = drawn(&old, &scene, &[full(SIZE)]);
        new.draw(&scene, &mut pixels, SIZE, &damage);
        assert!(pixels == drawn(&new, &scene, &[full(SIZE)]));
        assert!(new.change_damage(&new, SIZE).is_empty());
    }
}
