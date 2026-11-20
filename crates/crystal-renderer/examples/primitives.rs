//! Times the canvas primitives the compositor spends its frames in, at the
//! size of a large window (1152×781) on a 1920×1080 canvas.
//!
//! `cargo run --release -p crystal-renderer --example primitives`
use crystal_renderer::{BlurCache, Canvas, CornerRadii, GlassCache, GlassMask, Rect};
use std::hint::black_box;
use std::time::Instant;

const W: u32 = 1920;
const H: u32 = 1080;

fn time(name: &str, rect: Rect, mut run: impl FnMut()) {
    run();
    let rounds = 20;
    let started = Instant::now();
    for _ in 0..rounds {
        run();
    }
    let ms = started.elapsed().as_secs_f64() * 1000.0 / f64::from(rounds);
    let mpx = f64::from(rect.width) * f64::from(rect.height) / 1.0e6;
    println!(
        "{name:<28} {ms:7.3} ms  {:6.2} ns/px",
        ms * 1.0e6 / (mpx * 1.0e6)
    );
}

fn main() {
    let wallpaper: Vec<u32> = (0..W * H)
        .map(|i| 0xff00_0000 | ((i % W * 255 / W) << 16) | ((i / W * 255 / H) << 8) | 0x60)
        .collect();
    let mut pixels = wallpaper.clone();
    let rect = Rect {
        x: 384,
        y: 136,
        width: 1152,
        height: 781,
    };
    let window: Vec<u32> = (0..rect.width * rect.height)
        .map(|i| 0x8020_3040 + (i & 0xf))
        .collect();
    let opaque: Vec<u32> = window.iter().map(|p| p | 0xff00_0000).collect();
    let mut glass = GlassCache::default();
    glass.rebuild(&wallpaper, W, H, 28, 1);
    let mut blur = BlurCache::default();
    let full = Rect {
        x: 0,
        y: 0,
        width: W,
        height: H,
    };

    time("fill (full screen)", full, || {
        Canvas::new(&mut pixels, W, H).fill(full, 0xff10_2030);
    });
    time("blit_xrgb", rect, || {
        Canvas::new(&mut pixels, W, H).blit_xrgb(rect.x, rect.y, rect.width, rect.height, &opaque);
    });
    time("blit_argb (translucent)", rect, || {
        Canvas::new(&mut pixels, W, H).blit_argb(rect.x, rect.y, rect.width, rect.height, &window);
    });
    time("blit_window_buffer argb r8", rect, || {
        Canvas::new(&mut pixels, W, H).blit_window_buffer(
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rect.width,
            rect.height,
            &window,
            true,
            8,
            0,
        );
    });
    time("blend (scrim)", rect, || {
        Canvas::new(&mut pixels, W, H).blend(rect, 0x4000_0000);
    });
    time("shadow r8 blur40", rect, || {
        Canvas::new(&mut pixels, W, H).shadow(rect, 8, 40, (0, 18), 0x5000_0000);
    });
    time("shadow_spread", rect, || {
        Canvas::new(&mut pixels, W, H).shadow_spread(
            rect,
            CornerRadii::uniform(8.0),
            32,
            -8,
            (0, 12),
            0x5000_0000,
        );
    });
    time("glass_backdrop_from_cache", rect, || {
        let mut c = Canvas::new(&mut pixels, W, H);
        c.glass_backdrop_from_cache(
            rect,
            GlassMask::Corners(CornerRadii::uniform(8.0)),
            &mut glass,
        );
    });
    time("glass_backdrop live (miss)", rect, || {
        let mut c = Canvas::new(&mut pixels, W, H);
        // A changing pixel under the glass defeats the cache, like a drag.
        c.fill(
            Rect {
                x: rect.x,
                y: rect.y,
                width: 1,
                height: 1,
            },
            black_box(0xff00_0000) ^ (rect.x as u32),
        );
        blur.clear();
        c.glass_backdrop(
            rect,
            28,
            GlassMask::Corners(CornerRadii::uniform(8.0)),
            &mut blur,
        );
    });
    // Recomposing the same content under the glass hits the cache.
    let mut under = wallpaper.clone();
    time("glass_backdrop live (hit)", rect, || {
        under.copy_from_slice(&wallpaper);
        let mut c = Canvas::new(&mut under, W, H);
        c.glass_backdrop(
            rect,
            28,
            GlassMask::Corners(CornerRadii::uniform(8.0)),
            &mut blur,
        );
    });
    time("rounded_border r8", rect, || {
        Canvas::new(&mut pixels, W, H).rounded_border(rect, 8, 1, 0x40ff_ffff);
    });
    time("glass rebuild (wallpaper)", full, || {
        glass.rebuild(&wallpaper, W, H, 28, 1);
    });
    black_box(&pixels);
}
