//! Times compositor frames for a window dragged one pixel per frame across a
//! 1920×1080 desktop with a wallpaper, a glass taskbar, and a glass window.
//!
//! `cargo run --release -p crystal-comp --example drag_bench`
use crystal_comp::desktop::{
    Backend, DamageHistory, DecorationMetadata, DesktopState, HeadlessBackend, LayerKind,
    SurfaceLayer,
};
use crystal_renderer::{GlassKind, GlassRegion, Rect};
use std::sync::Arc;
use std::time::Instant;

const W: u32 = 1920;
const H: u32 = 1080;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let wallpaper: Arc<[u32]> = (0..W * H)
        .map(|i| {
            let (x, y) = (i % W, i / W);
            0xff00_0000 | ((x * 255 / W) << 16) | ((y * 255 / H) << 8) | 0x60
        })
        .collect();
    let (win_w, win_h) = (1152, 781);
    let window: Arc<[u32]> = vec![0x0000_0000; (win_w * win_h) as usize].into();
    let taskbar: Arc<[u32]> = vec![0x4020_2020; (W * 48) as usize].into();
    let layers = |x: i32| {
        vec![
            SurfaceLayer {
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: W,
                height: H,
                pixels: Arc::clone(&wallpaper),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
            },
            SurfaceLayer {
                client_id: 3,
                surface_id: 1,
                x,
                y: 136,
                width: win_w,
                height: win_h,
                pixels: Arc::clone(&window),
                kind: LayerKind::Application,
                argb: true,
                decoration: Some(DecorationMetadata {
                    title: "Beryl".into(),
                    app_id: "crystal-beryl".into(),
                    focused: true,
                    buffer_size: Some((win_w, win_h)),
                    ..DecorationMetadata::default()
                }),
                glass_regions: Arc::from([GlassRegion {
                    rect: Rect {
                        x: 0,
                        y: 0,
                        width: win_w,
                        height: win_h,
                    },
                    radius: 0,
                    kind: GlassKind::Read,
                }]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
            },
            SurfaceLayer {
                client_id: 2,
                surface_id: 1,
                x: 0,
                y: (H - 48) as i32,
                width: W,
                height: 48,
                pixels: Arc::clone(&taskbar),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
            },
        ]
    };
    let mut backend = HeadlessBackend::new(W, H)?;
    let mut desktop = DesktopState::new(W, H);
    desktop.set_blur_radius(28);
    desktop.set_layers(layers(384));
    desktop.render(&mut backend)?;
    let frames = 60;
    let started = Instant::now();
    let mut worst = 0.0f64;
    for frame in 1..=frames {
        desktop.set_layers(layers(384 + frame));
        let at = Instant::now();
        desktop.render(&mut backend)?;
        worst = worst.max(at.elapsed().as_secs_f64() * 1000.0);
    }
    let mean = started.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
    println!("drag: {mean:.2} ms mean, {worst:.2} ms worst per frame");
    let _ = backend.framebuffer();
    Ok(())
}
