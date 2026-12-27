//! Golden image tests for paths (1x, 1.25x, 2x), Font Awesome glyph path,
//! glass tint, synthetic text runs, and glyph coverage tolerance against the
//! legacy 16-sample supersampled rasterizer.
//!
//! Run with `CRYSTAL_UPDATE_GOLDENS=1` to regenerate golden PNGs under
//! `tests/goldens/`.

use crystal_renderer::{
    Canvas, CornerRadii, FontFace, GlassColors, Path, PathFiller, Rect, SoftwareFont, Transform2D,
    default_font_path, rgba,
};
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path as FsPath, PathBuf};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

const KAPPA: f32 = 0.552_284_8;
const BG: u32 = 0xff10_141f;

fn golden_dir() -> PathBuf {
    FsPath::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens")
}

fn encode_rgba_png(path: &FsPath, width: u32, height: u32, argb: &[u32]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = File::create(path).unwrap();
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let mut bytes = Vec::with_capacity(argb.len() * 4);
    for &pixel in argb {
        let a = ((pixel >> 24) & 255) as u8;
        let r = ((pixel >> 16) & 255) as u8;
        let g = ((pixel >> 8) & 255) as u8;
        let b = (pixel & 255) as u8;
        if a == 255 || a == 0 {
            bytes.extend_from_slice(&[r, g, b, a]);
        } else {
            let unpremul =
                |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            bytes.extend_from_slice(&[unpremul(r), unpremul(g), unpremul(b), a]);
        }
    }
    writer.write_image_data(&bytes).unwrap();
}

fn decode_rgba_png(path: &FsPath) -> (u32, u32, Vec<u8>) {
    let file = File::open(path).unwrap_or_else(|e| {
        panic!(
            "missing golden {}: {e} (run with CRYSTAL_UPDATE_GOLDENS=1)",
            path.display()
        )
    });
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn assert_or_update_golden(name: &str, width: u32, height: u32, argb: &[u32]) {
    let path = golden_dir().join(name);
    if std::env::var_os("CRYSTAL_UPDATE_GOLDENS").is_some() {
        encode_rgba_png(&path, width, height, argb);
        return;
    }
    let (gw, gh, expected_rgba) = decode_rgba_png(&path);
    assert_eq!((gw, gh), (width, height), "dimension mismatch for {name}");
    let mut actual_rgba = Vec::with_capacity(argb.len() * 4);
    for &pixel in argb {
        let a = ((pixel >> 24) & 255) as u8;
        let r = ((pixel >> 16) & 255) as u8;
        let g = ((pixel >> 8) & 255) as u8;
        let b = (pixel & 255) as u8;
        if a == 255 || a == 0 {
            actual_rgba.extend_from_slice(&[r, g, b, a]);
        } else {
            let unpremul =
                |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            actual_rgba.extend_from_slice(&[unpremul(r), unpremul(g), unpremul(b), a]);
        }
    }
    assert_eq!(actual_rgba, expected_rgba, "pixel mismatch for {name}");
}

/// Font Awesome Free 6 Solid `circle-info` glyph path (`viewBox="0 0 512 512"`,
/// CC BY 4.0):
/// `M256 512A256 256 0 1 0 256 0a256 256 0 1 0 0 512zM216 336h24V272H216c-13.3 0-24-10.7-24-24s10.7-24 24-24h48c13.3 0 24 10.7 24 24v88h8c13.3 0 24 10.7 24 24s-10.7 24-24 24H216c-13.3 0-24-10.7-24-24s10.7-24 24-24zm40-208a32 32 0 1 1 0 64 32 32 0 1 1 0-64z`
fn fa_circle_info_path() -> Path {
    let mut p = Path::new();
    let k256 = 256.0 * KAPPA;
    // Outer circle (CCW in screen space).
    p.move_to(256.0, 512.0);
    p.cubic_to(256.0 + k256, 512.0, 512.0, 256.0 + k256, 512.0, 256.0);
    p.cubic_to(512.0, 256.0 - k256, 256.0 + k256, 0.0, 256.0, 0.0);
    p.cubic_to(256.0 - k256, 0.0, 0.0, 256.0 - k256, 0.0, 256.0);
    p.cubic_to(0.0, 256.0 + k256, 256.0 - k256, 512.0, 256.0, 512.0);
    p.close();

    // Inner `i` stem cutout (CW in screen space).
    p.move_to(216.0, 336.0);
    p.line_to(240.0, 336.0);
    p.line_to(240.0, 272.0);
    p.line_to(216.0, 272.0);
    p.cubic_to(202.7, 272.0, 192.0, 261.3, 192.0, 248.0);
    p.cubic_to(192.0, 234.7, 202.7, 224.0, 216.0, 224.0);
    p.line_to(264.0, 224.0);
    p.cubic_to(277.3, 224.0, 288.0, 234.7, 288.0, 248.0);
    p.line_to(288.0, 336.0);
    p.line_to(296.0, 336.0);
    p.cubic_to(309.3, 336.0, 320.0, 346.7, 320.0, 360.0);
    p.cubic_to(320.0, 373.3, 309.3, 384.0, 296.0, 384.0);
    p.line_to(216.0, 384.0);
    p.cubic_to(202.7, 384.0, 192.0, 373.3, 192.0, 360.0);
    p.cubic_to(192.0, 346.7, 202.7, 336.0, 216.0, 336.0);
    p.close();

    // Inner `i` dot cutout (CW in screen space).
    let k32 = 32.0 * KAPPA;
    p.move_to(256.0, 128.0);
    p.cubic_to(256.0 + k32, 128.0, 288.0, 160.0 - k32, 288.0, 160.0);
    p.cubic_to(288.0, 160.0 + k32, 256.0 + k32, 192.0, 256.0, 192.0);
    p.cubic_to(256.0 - k32, 192.0, 224.0, 160.0 + k32, 224.0, 160.0);
    p.cubic_to(224.0, 160.0 - k32, 256.0 - k32, 128.0, 256.0, 128.0);
    p.close();
    p
}

/// A circle as four cubic quarter arcs (the renderer's own rounded corners
/// use the same constant).
fn push_circle(path: &mut Path, cx: f32, cy: f32, radius: f32) {
    let k = radius * 0.552_284_8;
    path.move_to(cx, cy - radius);
    path.cubic_to(cx + k, cy - radius, cx + radius, cy - k, cx + radius, cy);
    path.cubic_to(cx + radius, cy + k, cx + k, cy + radius, cx, cy + radius);
    path.cubic_to(cx - k, cy + radius, cx - radius, cy + k, cx - radius, cy);
    path.cubic_to(cx - radius, cy - k, cx - k, cy - radius, cx, cy - radius);
    path.close();
}

#[test]
fn path_goldens_at_1x_1_25x_and_2x() {
    let mut filler = PathFiller::new();
    let scales = [("1x", 1.0f32), ("1.25x", 1.25f32), ("2x", 2.0f32)];
    let fa_path = fa_circle_info_path();

    for (label, scale) in scales {
        // 1. Circle (logical 48x48, radius 18).
        let cw = (48.0 * scale).round() as u32;
        let ch = (48.0 * scale).round() as u32;
        let mut pixels = vec![BG; cw as usize * ch as usize];
        let mut circle = Path::new();
        push_circle(&mut circle, 24.0, 24.0, 18.0);
        {
            let mut canvas = Canvas::new(&mut pixels, cw, ch);
            filler.fill_canvas_transformed(
                &circle,
                Transform2D::scale(scale),
                &mut canvas,
                0xff4c_96ff,
            );
        }
        assert_or_update_golden(&format!("circle_{label}.png"), cw, ch, &pixels);

        // 2. Per-corner rounded rect (logical 64x48).
        let rw = (64.0 * scale).round() as u32;
        let rh = (48.0 * scale).round() as u32;
        let mut pixels = vec![BG; rw as usize * rh as usize];
        let mut rrect = Path::new();
        rrect.push_rounded_rect(
            Rect {
                x: 6,
                y: 6,
                width: 52,
                height: 36,
            },
            CornerRadii::new(16.0, 4.0, 12.0, 0.0),
        );
        {
            let mut canvas = Canvas::new(&mut pixels, rw, rh);
            filler.fill_canvas_transformed(
                &rrect,
                Transform2D::scale(scale),
                &mut canvas,
                0xff0a_66e8,
            );
        }
        assert_or_update_golden(&format!("rounded_rect_{label}.png"), rw, rh, &pixels);

        // 3. Font Awesome glyph path (logical 32x32, 2px margin around 28px glyph).
        let iw = (32.0 * scale).round() as u32;
        let ih = (32.0 * scale).round() as u32;
        let mut pixels = vec![BG; iw as usize * ih as usize];
        let icon_scale = (28.0 * scale) / 512.0;
        let offset = 2.0 * scale;
        {
            let mut canvas = Canvas::new(&mut pixels, iw, ih);
            filler.fill_canvas_transformed(
                &fa_path,
                Transform2D::scale_translate(icon_scale, icon_scale, offset, offset),
                &mut canvas,
                0xfff2_f3f6,
            );
        }
        assert_or_update_golden(&format!("fa_circle_info_{label}.png"), iw, ih, &pixels);
    }
}

#[test]
fn glass_tint_bright_and_dim_goldens() {
    let w = 160u32;
    let h = 120u32;
    let panel = Rect {
        x: 24,
        y: 20,
        width: 112,
        height: 68,
    };
    let radii = CornerRadii::uniform(16.0);

    let make_backdrop = |bright: bool| -> Vec<u32> {
        let mut out = vec![0u32; w as usize * h as usize];
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let (r, g, b) = if bright {
                    (
                        (185.0 + 60.0 * fx) as u32,
                        (210.0 + 35.0 * (1.0 - fy)) as u32,
                        (245.0 - 40.0 * fy) as u32,
                    )
                } else {
                    (
                        (24.0 + 75.0 * fx) as u32,
                        (20.0 + 55.0 * (1.0 - fy)) as u32,
                        (48.0 + 85.0 * fy) as u32,
                    )
                };
                out[(y * w + x) as usize] = 0xff00_0000 | (r << 16) | (g << 8) | b;
            }
        }
        out
    };

    let mut bright_pixels = make_backdrop(true);
    Canvas::new(&mut bright_pixels, w, h).glass_tint(
        panel,
        radii,
        GlassColors {
            glass_hi: rgba(0xff_ffff, 184),
            glass: rgba(0xff_ffff, 117),
            rim: rgba(0xff_ffff, 242),
            edge: rgba(0x14_1e3c, 28),
            shade: rgba(0x14_1e3c, 15),
            shadow: Some(rgba(0x18_2040, 46)),
        },
    );
    assert_or_update_golden("glass_tint_bright.png", w, h, &bright_pixels);

    let mut dim_pixels = make_backdrop(false);
    Canvas::new(&mut dim_pixels, w, h).glass_tint(
        panel,
        radii,
        GlassColors {
            glass_hi: rgba(0x3c_4050, 140),
            glass: rgba(0x1c_1e28, 122),
            rim: rgba(0xff_ffff, 56),
            edge: rgba(0xff_ffff, 28),
            shade: rgba(0x00_0000, 64),
            shadow: Some(rgba(0x00_0000, 115)),
        },
    );
    assert_or_update_golden("glass_tint_dim.png", w, h, &dim_pixels);
}

#[test]
fn synthetic_glyph_run_goldens_and_supersample_tolerance() {
    let ttf = build_synthetic_ttf();
    let mut font = SoftwareFont::from_bytes(ttf.clone()).unwrap();

    for (label, size, w, h) in [("1x", 24u16, 120u32, 40u32), ("2x", 48u16, 240u32, 80u32)] {
        let mut pixels = vec![BG; w as usize * h as usize];
        let run = font.layout("AVOL", FontFace::Ui, size);
        let mut canvas = Canvas::new(&mut pixels, w, h);
        font.draw_run(&mut canvas, 8, 6, &run, 0xfff2_f3f6);
        assert_or_update_golden(&format!("glyph_run_{label}.png"), w, h, &pixels);
    }

    verify_font_matches_old_supersampler(&mut font, &ttf, "AVOL", &[16, 24, 32], 4.0);
}

#[test]
fn installed_font_glyphs_match_old_supersampling_within_tolerance() {
    let Some(path) = default_font_path() else {
        return;
    };
    let bytes = std::fs::read(&path).unwrap();
    let mut font = SoftwareFont::from_bytes(bytes.clone()).unwrap();
    verify_font_matches_old_supersampler(
        &mut font,
        &bytes,
        "Crystal AV 0123456789",
        &[13, 20, 32],
        5.5,
    );
}

fn verify_font_matches_old_supersampler(
    font: &mut SoftwareFont,
    ttf_bytes: &[u8],
    sample: &str,
    sizes: &[u16],
    max_mean_diff: f64,
) {
    let face = Face::parse(ttf_bytes, 0).unwrap();
    let mut single = [0u32; 128 * 128];

    for &pixel_size in sizes {
        let run = font.layout(sample, FontFace::Ui, pixel_size);

        // Render the exact same run using the legacy 16-sample supersampled
        // algorithm and compare raw glyph coverage.
        let mut total_pixels = 0usize;
        let mut sum_abs_diff = 0u64;
        let mut within_24 = 0usize;
        let mut within_34 = 0usize;

        for positioned in &run.glyphs {
            let gid = GlyphId(positioned.glyph_id);
            let old = old_rasterize_glyph(&face, gid, pixel_size);
            if old.width == 0 || old.height == 0 {
                continue;
            }
            // Extract new analytical mask by drawing a 1-glyph TextRun onto
            // transparent black with white (so out_a == mask coverage).
            single.fill(0);
            let one_run = crystal_renderer::TextRun {
                face: FontFace::Ui,
                pixel_size,
                baseline: 0,
                ascender: run.ascender,
                descender: run.descender,
                line_height: run.line_height,
                width: positioned.advance,
                rtl: false,
                glyphs: vec![crystal_renderer::PositionedGlyph {
                    glyph_id: positioned.glyph_id,
                    font_index: positioned.font_index,
                    x: 0,
                    y: 0,
                    advance: positioned.advance,
                }],
            };
            {
                let mut c = Canvas::new(&mut single, 128, 128);
                font.draw_run(&mut c, -old.left, old.top, &one_run, 0xffff_ffff);
            }
            for row in 0..old.height {
                for col in 0..old.width {
                    let old_a = old.alpha[(row * old.width + col) as usize];
                    let new_a = (single[(row * 128 + col) as usize] >> 24) as u8;
                    let diff = old_a.abs_diff(new_a);
                    sum_abs_diff += u64::from(diff);
                    if diff <= 24 {
                        within_24 += 1;
                    }
                    if diff <= 34 {
                        within_34 += 1;
                    }
                    total_pixels += 1;
                }
            }
        }
        assert!(total_pixels > 0);
        let mean_diff = sum_abs_diff as f64 / total_pixels as f64;
        let pct_24 = within_24 as f64 / total_pixels as f64;
        let pct_34 = within_34 as f64 / total_pixels as f64;
        assert!(
            mean_diff <= max_mean_diff,
            "size {pixel_size}: mean abs diff {mean_diff:.2} exceeded {max_mean_diff}"
        );
        assert!(
            pct_24 >= 0.92,
            "size {pixel_size}: only {:.1}% of pixels within 24/255",
            pct_24 * 100.0
        );
        assert!(
            pct_34 >= 0.98,
            "size {pixel_size}: only {:.1}% of pixels within 34/255",
            pct_34 * 100.0
        );
    }
}

// --- Legacy 16-sample supersampled reference implementation for tolerance test ---

struct OldMask {
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    alpha: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
struct OldPoint {
    x: f32,
    y: f32,
}

#[derive(Default)]
struct OldFlattenedOutline {
    contours: Vec<Vec<OldPoint>>,
    current: Vec<OldPoint>,
    cursor: OldPoint,
}

impl OldFlattenedOutline {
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

impl OutlineBuilder for OldFlattenedOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_contour();
        self.cursor = OldPoint { x, y };
        self.current.push(self.cursor);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.cursor = OldPoint { x, y };
        self.current.push(self.cursor);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let start = self.cursor;
        let control = OldPoint { x: x1, y: y1 };
        let end = OldPoint { x, y };
        let steps = old_curve_steps(&[start, control, end]);
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let inv = 1.0 - t;
            self.current.push(OldPoint {
                x: inv * inv * start.x + 2.0 * inv * t * control.x + t * t * end.x,
                y: inv * inv * start.y + 2.0 * inv * t * control.y + t * t * end.y,
            });
        }
        self.cursor = end;
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let start = self.cursor;
        let first = OldPoint { x: x1, y: y1 };
        let second = OldPoint { x: x2, y: y2 };
        let end = OldPoint { x, y };
        let steps = old_curve_steps(&[start, first, second, end]);
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let inv = 1.0 - t;
            self.current.push(OldPoint {
                x: inv.powi(3) * start.x
                    + 3.0 * inv * inv * t * first.x
                    + 3.0 * inv * t * t * second.x
                    + t.powi(3) * end.x,
                y: inv.powi(3) * start.y
                    + 3.0 * inv * inv * t * first.y
                    + 3.0 * inv * t * t * second.y
                    + t.powi(3) * end.y,
            });
        }
        self.cursor = end;
    }
    fn close(&mut self) {
        self.finish_contour();
    }
}

fn old_curve_steps(points: &[OldPoint]) -> usize {
    let length = points
        .windows(2)
        .map(|edge| (edge[1].x - edge[0].x).hypot(edge[1].y - edge[0].y))
        .sum::<f32>();
    (length / 32.0).ceil().clamp(4.0, 48.0) as usize
}

fn old_winding_contains(contours: &[Vec<OldPoint>], x: f32, y: f32) -> bool {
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

fn old_rasterize_glyph(face: &Face<'_>, glyph: GlyphId, pixel_size: u16) -> OldMask {
    let scale = f32::from(pixel_size) / f32::from(face.units_per_em());
    let mut outline = OldFlattenedOutline::default();
    let Some(bounds) = face.outline_glyph(glyph, &mut outline) else {
        return OldMask {
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            alpha: Vec::new(),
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
        return OldMask {
            width: 0,
            height: 0,
            left,
            top,
            alpha: Vec::new(),
        };
    }
    let contours = outline
        .contours
        .into_iter()
        .map(|contour| {
            contour
                .into_iter()
                .map(|point| OldPoint {
                    x: point.x * scale - left as f32,
                    y: top as f32 - point.y * scale,
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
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
    let mut alpha = vec![0u8; width as usize * height as usize];
    for y in 0..height {
        for x in 0..width {
            let covered = SAMPLES
                .iter()
                .filter(|(sx, sy)| old_winding_contains(&contours, x as f32 + sx, y as f32 + sy))
                .count();
            alpha[(y * width + x) as usize] = ((covered * 255 + 8) / 16) as u8;
        }
    }
    OldMask {
        width,
        height,
        left,
        top,
        alpha,
    }
}

// --- Deterministic minimal in-memory TrueType font builder (no bundled files) ---

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}
fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}
fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn encode_simple_glyph(contours: &[&[(i16, i16, bool)]]) -> Vec<u8> {
    if contours.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (mut xmin, mut ymin, mut xmax, mut ymax) = (i16::MAX, i16::MAX, i16::MIN, i16::MIN);
    for contour in contours {
        for &(x, y, _) in *contour {
            xmin = xmin.min(x);
            ymin = ymin.min(y);
            xmax = xmax.max(x);
            ymax = ymax.max(y);
        }
    }
    push_i16(&mut out, contours.len() as i16);
    push_i16(&mut out, xmin);
    push_i16(&mut out, ymin);
    push_i16(&mut out, xmax);
    push_i16(&mut out, ymax);

    let mut total = 0u16;
    for contour in contours {
        total += contour.len() as u16;
        push_u16(&mut out, total - 1);
    }
    push_u16(&mut out, 0); // instructionLength

    for contour in contours {
        for &(_, _, on_curve) in *contour {
            out.push(if on_curve { 0x01 } else { 0x00 });
        }
    }
    let mut prev_x = 0i16;
    for contour in contours {
        for &(x, _, _) in *contour {
            push_i16(&mut out, x - prev_x);
            prev_x = x;
        }
    }
    let mut prev_y = 0i16;
    for contour in contours {
        for &(_, y, _) in *contour {
            push_i16(&mut out, y - prev_y);
            prev_y = y;
        }
    }
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

fn build_synthetic_ttf() -> Vec<u8> {
    // Glyphs: 0=.notdef, 1=' ', 2='A', 3='L', 4='O', 5='V'
    let g_empty: Vec<u8> = Vec::new();
    let g_a = encode_simple_glyph(&[
        &[
            (40, 0, true),
            (300, 720, true),
            (400, 720, true),
            (660, 0, true),
            (540, 0, true),
            (465, 220, true),
            (235, 220, true),
            (160, 0, true),
        ],
        &[(270, 320, true), (430, 320, true), (350, 560, true)],
    ]);
    let g_l = encode_simple_glyph(&[&[
        (80, 0, true),
        (80, 720, true),
        (190, 720, true),
        (190, 100, true),
        (540, 100, true),
        (540, 0, true),
    ]]);
    let g_o = encode_simple_glyph(&[
        &[
            (380, 720, true),
            (710, 720, false),
            (710, 360, true),
            (710, 0, false),
            (380, 0, true),
            (50, 0, false),
            (50, 360, true),
            (50, 720, false),
        ],
        &[
            (380, 610, true),
            (160, 610, false),
            (160, 360, true),
            (160, 110, false),
            (380, 110, true),
            (600, 110, false),
            (600, 360, true),
            (600, 610, false),
        ],
    ]);
    let g_v = encode_simple_glyph(&[&[
        (40, 720, true),
        (160, 720, true),
        (350, 150, true),
        (540, 720, true),
        (660, 720, true),
        (410, 0, true),
        (290, 0, true),
    ]]);

    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for g in [&g_empty, &g_empty, &g_a, &g_l, &g_o, &g_v] {
        push_u32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
    }
    push_u32(&mut loca, glyf.len() as u32);
    if glyf.is_empty() {
        glyf.resize(4, 0);
    }

    // cmap (Format 4)
    let mut cmap = Vec::new();
    push_u16(&mut cmap, 0); // version
    push_u16(&mut cmap, 1); // numTables
    push_u16(&mut cmap, 3); // platformID = Windows
    push_u16(&mut cmap, 1); // encodingID = Unicode BMP
    push_u32(&mut cmap, 12); // offset
    let codes: [(u16, u16); 6] = [
        (0x0020, 1),
        (0x0041, 2),
        (0x004C, 3),
        (0x004F, 4),
        (0x0056, 5),
        (0xFFFF, 0),
    ];
    let seg_count = codes.len() as u16;
    let sub_len = 16 + seg_count * 8;
    push_u16(&mut cmap, 4); // format
    push_u16(&mut cmap, sub_len);
    push_u16(&mut cmap, 0); // language
    push_u16(&mut cmap, seg_count * 2); // segCountX2
    push_u16(&mut cmap, 8); // searchRange
    push_u16(&mut cmap, 2); // entrySelector
    push_u16(&mut cmap, seg_count * 2 - 8); // rangeShift
    for &(cp, _) in &codes {
        push_u16(&mut cmap, cp);
    }
    push_u16(&mut cmap, 0); // reservedPad
    for &(cp, _) in &codes {
        push_u16(&mut cmap, cp);
    }
    for &(cp, gid) in &codes {
        let delta = if cp == 0xFFFF {
            1i16
        } else {
            (gid as i32 - cp as i32) as i16
        };
        push_i16(&mut cmap, delta);
    }
    for _ in &codes {
        push_u16(&mut cmap, 0);
    }

    // head (54 bytes)
    let mut head = Vec::new();
    push_u16(&mut head, 1);
    push_u16(&mut head, 0);
    push_u32(&mut head, 0x0001_0000);
    push_u32(&mut head, 0);
    push_u32(&mut head, 0x5F0F_3CF5);
    push_u16(&mut head, 0x0003);
    push_u16(&mut head, 1000); // unitsPerEm
    head.extend_from_slice(&[0; 16]); // created + modified
    push_i16(&mut head, 0);
    push_i16(&mut head, 0);
    push_i16(&mut head, 710);
    push_i16(&mut head, 720);
    push_u16(&mut head, 0);
    push_u16(&mut head, 8);
    push_i16(&mut head, 2);
    push_i16(&mut head, 1); // indexToLocFormat = long
    push_i16(&mut head, 0);

    // hhea (36 bytes)
    let mut hhea = Vec::new();
    push_u16(&mut hhea, 1);
    push_u16(&mut hhea, 0);
    push_i16(&mut hhea, 800);
    push_i16(&mut hhea, -200);
    push_i16(&mut hhea, 0);
    push_u16(&mut hhea, 760);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 710);
    push_i16(&mut hhea, 1);
    push_i16(&mut hhea, 0);
    push_i16(&mut hhea, 0);
    hhea.extend_from_slice(&[0; 8]);
    push_i16(&mut hhea, 0);
    push_u16(&mut hhea, 6);

    // hmtx (6 * 4 bytes)
    let mut hmtx = Vec::new();
    for (adv, lsb) in [
        (500u16, 0i16),
        (320, 0),
        (700, 40),
        (600, 80),
        (760, 50),
        (700, 40),
    ] {
        push_u16(&mut hmtx, adv);
        push_i16(&mut hmtx, lsb);
    }

    // kern (pair A + V -> -120)
    let mut kern = Vec::new();
    push_u16(&mut kern, 0); // version
    push_u16(&mut kern, 1); // nTables
    push_u16(&mut kern, 0); // subtable version
    push_u16(&mut kern, 20); // subtable length
    push_u16(&mut kern, 0x0001); // coverage: horizontal format 0
    push_u16(&mut kern, 1); // nPairs
    push_u16(&mut kern, 6); // searchRange
    push_u16(&mut kern, 0); // entrySelector
    push_u16(&mut kern, 0); // rangeShift
    push_u16(&mut kern, 2); // 'A'
    push_u16(&mut kern, 5); // 'V'
    push_i16(&mut kern, -120);

    // maxp (32 bytes)
    let mut maxp = Vec::new();
    push_u32(&mut maxp, 0x0001_0000);
    push_u16(&mut maxp, 6);
    push_u16(&mut maxp, 32);
    push_u16(&mut maxp, 4);
    maxp.resize(32, 0);

    let tables: [(&[u8; 4], Vec<u8>); 8] = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"kern", kern),
        (b"loca", loca),
        (b"maxp", maxp),
    ];

    let num_tables = tables.len() as u16;
    let header_len = 12 + tables.len() * 16;
    let mut sfnt = Vec::new();
    push_u32(&mut sfnt, 0x0001_0000);
    push_u16(&mut sfnt, num_tables);
    push_u16(&mut sfnt, 128);
    push_u16(&mut sfnt, 3);
    push_u16(&mut sfnt, 0);

    let mut offset = header_len;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(*tag);
        push_u32(&mut sfnt, 0);
        push_u32(&mut sfnt, offset as u32);
        push_u32(&mut sfnt, data.len() as u32);
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    sfnt
}
