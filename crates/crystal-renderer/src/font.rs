use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

#[derive(Clone)]
struct GlyphMask {
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    advance: i32,
    alpha: Arc<[u8]>,
}

pub struct SoftwareFont {
    data: Arc<[u8]>,
    cache: HashMap<(u16, u16), GlyphMask>,
}

impl SoftwareFont {
    pub fn from_bytes(data: impl Into<Arc<[u8]>>) -> io::Result<Self> {
        let data = data.into();
        Face::parse(&data, 0)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid TTF/OTF font"))?;
        Ok(Self {
            data,
            cache: HashMap::new(),
        })
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        Self::from_bytes(Arc::<[u8]>::from(std::fs::read(path)?))
    }

    pub fn open_default() -> io::Result<Self> {
        let path = default_font_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no supported system font found")
        })?;
        Self::open(&path)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        pixels: &mut [u32],
        width: u32,
        height: u32,
        mut x: i32,
        top: i32,
        text: &str,
        color: u32,
        pixel_size: u16,
    ) -> i32 {
        if pixels.len() != width as usize * height as usize || pixel_size == 0 {
            return x;
        }
        let Ok(face) = Face::parse(&self.data, 0) else {
            return x;
        };
        let scale = f32::from(pixel_size) / f32::from(face.units_per_em());
        let baseline = top + (f32::from(face.ascender()) * scale).ceil() as i32;
        let mut previous = None;
        for character in text.chars() {
            let glyph = face
                .glyph_index(character)
                .or_else(|| face.glyph_index('\u{fffd}'));
            let Some(glyph) = glyph else {
                continue;
            };
            if let Some(left) = previous {
                x += kerning(&face, left, glyph, scale);
            }
            let key = (glyph.0, pixel_size);
            let mask = self
                .cache
                .entry(key)
                .or_insert_with(|| rasterize_glyph(&face, glyph, pixel_size));
            blend_mask(
                pixels,
                width,
                height,
                x + mask.left,
                baseline - mask.top,
                mask,
                color,
            );
            x += mask.advance;
            previous = Some(glyph);
        }
        x
    }

    pub fn cached_glyphs(&self) -> usize {
        self.cache.len()
    }
}

pub fn default_font_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CRYSTAL_FONT").map(PathBuf::from)
        && path.is_file()
    {
        return Some(path);
    }
    [
        "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|path| path.is_file())
}

fn rasterize_glyph(face: &Face<'_>, glyph: GlyphId, pixel_size: u16) -> GlyphMask {
    let scale = f32::from(pixel_size) / f32::from(face.units_per_em());
    let advance = (f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale).round() as i32;
    let mut outline = FlattenedOutline::default();
    let Some(bounds) = face.outline_glyph(glyph, &mut outline) else {
        return GlyphMask {
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            advance,
            alpha: Arc::from([]),
        };
    };
    outline.finish_contour();
    let left = (f32::from(bounds.x_min) * scale).floor() as i32 - 1;
    let right = (f32::from(bounds.x_max) * scale).ceil() as i32 + 1;
    let bottom = (f32::from(bounds.y_min) * scale).floor() as i32 - 1;
    let top = (f32::from(bounds.y_max) * scale).ceil() as i32 + 1;
    let width = right.saturating_sub(left) as u32;
    let height = top.saturating_sub(bottom) as u32;
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return GlyphMask {
            width: 0,
            height: 0,
            left,
            top,
            advance,
            alpha: Arc::from([]),
        };
    }
    let contours = outline
        .contours
        .into_iter()
        .map(|contour| {
            contour
                .into_iter()
                .map(|point| Point {
                    x: point.x * scale - left as f32,
                    y: top as f32 - point.y * scale,
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut alpha = vec![0u8; width as usize * height as usize];
    const SAMPLES: [(f32, f32); 16] = [
        (0.125, 0.125),
        (0.375, 0.125),
        (0.625, 0.125),
        (0.875, 0.125),
        (0.125, 0.375),
        (0.375, 0.375),
        (0.625, 0.375),
        (0.875, 0.375),
        (0.125, 0.625),
        (0.375, 0.625),
        (0.625, 0.625),
        (0.875, 0.625),
        (0.125, 0.875),
        (0.375, 0.875),
        (0.625, 0.875),
        (0.875, 0.875),
    ];
    for y in 0..height {
        for x in 0..width {
            let covered = SAMPLES
                .iter()
                .filter(|(sample_x, sample_y)| {
                    winding_contains(&contours, x as f32 + sample_x, y as f32 + sample_y)
                })
                .count();
            alpha[(y * width + x) as usize] = ((covered * 255 + 8) / 16) as u8;
        }
    }
    GlyphMask {
        width,
        height,
        left,
        top,
        advance,
        alpha: alpha.into(),
    }
}

fn kerning(face: &Face<'_>, left: GlyphId, right: GlyphId, scale: f32) -> i32 {
    let value = face
        .tables()
        .kern
        .into_iter()
        .flat_map(|table| table.subtables)
        .filter(|table| table.horizontal && !table.variable && !table.has_cross_stream)
        .find_map(|table| table.glyphs_kerning(left, right))
        .unwrap_or(0);
    (f32::from(value) * scale).round() as i32
}

#[derive(Clone, Copy, Default)]
struct Point {
    x: f32,
    y: f32,
}

#[derive(Default)]
struct FlattenedOutline {
    contours: Vec<Vec<Point>>,
    current: Vec<Point>,
    cursor: Point,
}

impl FlattenedOutline {
    fn finish_contour(&mut self) {
        if self.current.len() >= 2 {
            if self
                .current
                .first()
                .zip(self.current.last())
                .is_some_and(|(first, last)| {
                    (first.x - last.x).abs() > f32::EPSILON
                        || (first.y - last.y).abs() > f32::EPSILON
                })
            {
                self.current.push(self.current[0]);
            }
            self.contours.push(std::mem::take(&mut self.current));
        } else {
            self.current.clear();
        }
    }
}

impl OutlineBuilder for FlattenedOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_contour();
        self.cursor = Point { x, y };
        self.current.push(self.cursor);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cursor = Point { x, y };
        self.current.push(self.cursor);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let start = self.cursor;
        let control = Point { x: x1, y: y1 };
        let end = Point { x, y };
        let steps = curve_steps(&[start, control, end]);
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let inverse = 1.0 - t;
            self.current.push(Point {
                x: inverse * inverse * start.x + 2.0 * inverse * t * control.x + t * t * end.x,
                y: inverse * inverse * start.y + 2.0 * inverse * t * control.y + t * t * end.y,
            });
        }
        self.cursor = end;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let start = self.cursor;
        let first = Point { x: x1, y: y1 };
        let second = Point { x: x2, y: y2 };
        let end = Point { x, y };
        let steps = curve_steps(&[start, first, second, end]);
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let inverse = 1.0 - t;
            self.current.push(Point {
                x: inverse.powi(3) * start.x
                    + 3.0 * inverse * inverse * t * first.x
                    + 3.0 * inverse * t * t * second.x
                    + t.powi(3) * end.x,
                y: inverse.powi(3) * start.y
                    + 3.0 * inverse * inverse * t * first.y
                    + 3.0 * inverse * t * t * second.y
                    + t.powi(3) * end.y,
            });
        }
        self.cursor = end;
    }

    fn close(&mut self) {
        self.finish_contour();
    }
}

fn curve_steps(points: &[Point]) -> usize {
    let length = points
        .windows(2)
        .map(|edge| (edge[1].x - edge[0].x).hypot(edge[1].y - edge[0].y))
        .sum::<f32>();
    (length / 32.0).ceil().clamp(4.0, 48.0) as usize
}

fn winding_contains(contours: &[Vec<Point>], x: f32, y: f32) -> bool {
    let mut winding = 0i32;
    for contour in contours {
        for edge in contour.windows(2) {
            let (start, end) = (edge[0], edge[1]);
            let side = (end.x - start.x) * (y - start.y) - (x - start.x) * (end.y - start.y);
            if start.y <= y && end.y > y && side > 0.0 {
                winding += 1;
            } else if start.y > y && end.y <= y && side < 0.0 {
                winding -= 1;
            }
        }
    }
    winding != 0
}

#[allow(clippy::too_many_arguments)]
fn blend_mask(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    mask: &GlyphMask,
    color: u32,
) {
    for row in 0..mask.height {
        let target_y = y + row as i32;
        if !(0..height as i32).contains(&target_y) {
            continue;
        }
        for column in 0..mask.width {
            let target_x = x + column as i32;
            if !(0..width as i32).contains(&target_x) {
                continue;
            }
            let coverage = u32::from(mask.alpha[(row * mask.width + column) as usize]);
            if coverage == 0 {
                continue;
            }
            let scale = |channel: u32| (channel * coverage + 127) / 255;
            let source = (scale((color >> 24) & 255) << 24)
                | (scale((color >> 16) & 255) << 16)
                | (scale((color >> 8) & 255) << 8)
                | scale(color & 255);
            let index = target_y as usize * width as usize + target_x as usize;
            pixels[index] = super::over(source, pixels[index]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattened_curves_close_and_generate_winding_area() {
        let mut outline = FlattenedOutline::default();
        outline.move_to(0.0, 0.0);
        outline.quad_to(50.0, 100.0, 100.0, 0.0);
        outline.line_to(0.0, 0.0);
        outline.close();
        assert!(outline.contours[0].len() > 5);
        assert!(winding_contains(&outline.contours, 50.0, 20.0));
        assert!(!winding_contains(&outline.contours, 50.0, 80.0));
    }

    #[test]
    fn installed_font_rasterizes_antialiased_cached_glyphs() {
        let Some(path) = default_font_path() else {
            return;
        };
        let mut font = SoftwareFont::open(&path).unwrap();
        let mut pixels = vec![0xff101010; 160 * 48];
        let end = font.draw(&mut pixels, 160, 48, 4, 4, "Crystal AV", 0xffffffff, 20);
        assert!(end > 40);
        assert!(pixels.iter().any(|pixel| *pixel != 0xff101010));
        assert!(pixels.iter().any(|pixel| {
            let channel = pixel & 255;
            channel > 0x10 && channel < 0xff
        }));
        let cached = font.cached_glyphs();
        font.draw(&mut pixels, 160, 48, 4, 4, "Crystal AV", 0xffffffff, 20);
        assert_eq!(font.cached_glyphs(), cached);
    }
}
