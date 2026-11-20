//! Times whole compositor frames for the scenes a laptop session spends its
//! energy on, through the same `DesktopState::render` every backend uses.
//!
//! `cargo run --release -p crystal-comp --example frame_profile [-- --gpu]`
use crystal_comp::desktop::{
    DamageHistory, DecorationMetadata, DesktopState, HeadlessBackend, InputEvent, LayerKind,
    SurfaceLayer,
};
use crystal_comp::gpu::{GpuPainter, OffscreenBackend};
use crystal_renderer::{GlassKind, GlassRegion, Rect};
use crystal_sys::gpu::Device;
use std::sync::Arc;
use std::time::Instant;

const W: u32 = 1920;
const H: u32 = 1080;

struct Scene {
    wallpaper: Arc<[u32]>,
    taskbar: Arc<[u32]>,
    taskbar_history: DamageHistory,
    windows: Vec<Window>,
}

struct Window {
    id: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pixels: Arc<[u32]>,
    history: DamageHistory,
    glass: GlassKind,
}

impl Scene {
    fn new() -> Self {
        let wallpaper: Arc<[u32]> = (0..W * H)
            .map(|i| {
                let (x, y) = (i % W, i / W);
                0xff00_0000 | ((x * 255 / W) << 16) | ((y * 255 / H) << 8) | 0x60
            })
            .collect();
        Self {
            wallpaper,
            taskbar: vec![0x4020_2020; (W * 48) as usize].into(),
            taskbar_history: DamageHistory::default(),
            windows: Vec::new(),
        }
    }

    fn window(&mut self, x: i32, y: i32, w: u32, h: u32, glass: GlassKind) {
        let id = self.windows.len() as u32 + 1;
        self.windows.push(Window {
            id,
            x,
            y,
            w,
            h,
            pixels: vec![0x2010_1010; (w * h) as usize].into(),
            history: DamageHistory::default(),
            glass,
        });
    }

    fn layers(&self) -> Vec<SurfaceLayer> {
        let mut layers = vec![SurfaceLayer {
            client_id: 1,
            surface_id: 1,
            x: 0,
            y: 0,
            width: W,
            height: H,
            pixels: Arc::clone(&self.wallpaper),
            kind: LayerKind::Wallpaper,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
        }];
        for (index, window) in self.windows.iter().enumerate() {
            layers.push(SurfaceLayer {
                client_id: 10 + u64::from(window.id),
                surface_id: 1,
                x: window.x,
                y: window.y,
                width: window.w,
                height: window.h,
                pixels: Arc::clone(&window.pixels),
                kind: LayerKind::Application,
                argb: true,
                decoration: Some(DecorationMetadata {
                    title: format!("Window {}", window.id),
                    app_id: "bench".into(),
                    focused: index + 1 == self.windows.len(),
                    buffer_size: Some((window.w, window.h)),
                    ..DecorationMetadata::default()
                }),
                glass_regions: Arc::from([GlassRegion {
                    rect: Rect {
                        x: 0,
                        y: 0,
                        width: window.w,
                        height: window.h,
                    },
                    radius: 0,
                    kind: window.glass,
                }]),
                history: window.history.clone(),
                dmabuf: None,
                source_offset: (0, 0),
            });
        }
        layers.push(SurfaceLayer {
            client_id: 2,
            surface_id: 1,
            x: 0,
            y: (H - 48) as i32,
            width: W,
            height: 48,
            pixels: Arc::clone(&self.taskbar),
            kind: LayerKind::Panel,
            argb: true,
            decoration: None,
            glass_regions: Arc::from([]),
            history: self.taskbar_history.clone(),
            dmabuf: None,
            source_offset: (0, 0),
        });
        layers
    }
}

thread_local! {
    static GPU: bool = std::env::args().any(|argument| argument == "--gpu");
}

/// The backend under test: software (`HeadlessBackend`) or, with `--gpu`,
/// Vulkan rendering into an offscreen target, waiting for the GPU each frame.
enum Bench {
    Software(HeadlessBackend),
    Gpu(Box<OffscreenBackend>),
}

impl Bench {
    fn new() -> Self {
        if GPU.with(|gpu| *gpu) {
            let device = Device::open(None, false).expect("a Vulkan GPU");
            let mut painter = GpuPainter::new(device, W, H).unwrap();
            painter.add_offscreen_target().unwrap();
            Self::Gpu(Box::new(OffscreenBackend::new(painter)))
        } else {
            Self::Software(HeadlessBackend::new(W, H).unwrap())
        }
    }

    fn render(&mut self, desktop: &mut DesktopState) {
        match self {
            Self::Software(backend) => desktop.render(backend).unwrap(),
            Self::Gpu(backend) => desktop.render(backend.as_mut()).unwrap(),
        };
    }

    fn waited_ms(&mut self) -> f64 {
        match self {
            Self::Software(_) => 0.0,
            Self::Gpu(backend) => std::mem::take(&mut backend.waited).as_secs_f64() * 1000.0,
        }
    }

    fn damage(&self, desktop: &DesktopState) -> u64 {
        match self {
            Self::Software(backend) => backend
                .last_damage()
                .iter()
                .map(|r| u64::from(r.width) * u64::from(r.height))
                .sum(),
            Self::Gpu(_) => desktop.last_damaged_pixels(),
        }
    }
}

fn measure(name: &str, frames: u32, mut step: impl FnMut(u32, &mut DesktopState, &mut Bench)) {
    let mut backend = Bench::new();
    let mut desktop = DesktopState::new(W, H);
    desktop.set_blur_radius(28);
    step(0, &mut desktop, &mut backend);
    backend.render(&mut desktop);
    backend.waited_ms();
    let mut waited = 0.0f64;
    let mut total = 0.0f64;
    let mut worst = 0.0f64;
    let mut pixels = 0u64;
    for frame in 1..=frames {
        let at = Instant::now();
        step(frame, &mut desktop, &mut backend);
        backend.render(&mut desktop);
        let ms = at.elapsed().as_secs_f64() * 1000.0;
        waited += backend.waited_ms();
        total += ms;
        worst = worst.max(ms);
        pixels += backend.damage(&desktop);
    }
    let mean = total / f64::from(frames);
    let cpu = (total - waited) / f64::from(frames);
    println!(
        "{name:<34} {mean:7.2} ms mean {worst:7.2} ms worst {:6.2} Mpx/frame  cpu {cpu:5.2} ms",
        pixels as f64 / f64::from(frames) / 1.0e6
    );
}

fn main() {
    let frames = 30;
    let drag = |name: &str, under: bool, w: u32, h: u32| {
        let mut scene = Scene::new();
        if under {
            scene.window(200, 100, 1300, 850, GlassKind::Read);
        }
        scene.window(384, 136, w, h, GlassKind::Read);
        measure(name, frames, move |f, desktop, _| {
            scene.windows.last_mut().unwrap().x = 384 + f as i32;
            desktop.set_layers(scene.layers());
        });
    };
    drag("drag 1152x781 over wallpaper", false, 1152, 781);
    drag("drag 1152x781 over a window", true, 1152, 781);
    drag("drag 640x420 over wallpaper", false, 640, 420);
    {
        let mut scene = Scene::new();
        scene.window(384, 136, 1152, 781, GlassKind::Read);
        let layers = scene.layers();
        measure(
            "pointer move over wallpaper",
            frames,
            move |f, desktop, _| {
                if f == 0 {
                    desktop.set_layers(layers.clone());
                }
                desktop.handle_input(InputEvent::PointerMotion {
                    x: 100.0 + f64::from(f),
                    y: 600.0,
                });
            },
        );
    }
    {
        let mut scene = Scene::new();
        scene.window(384, 136, 1152, 781, GlassKind::Read);
        let layers = scene.layers();
        measure(
            "pointer move over glass window",
            frames,
            move |f, desktop, _| {
                if f == 0 {
                    desktop.set_layers(layers.clone());
                }
                desktop.handle_input(InputEvent::PointerMotion {
                    x: 600.0 + f64::from(f),
                    y: 400.0,
                });
            },
        );
    }
    {
        let mut scene = Scene::new();
        scene.window(200, 100, 1300, 850, GlassKind::Read);
        scene.window(384, 136, 1152, 781, GlassKind::Read);
        let layers = scene.layers();
        measure(
            "pointer move over stacked glass",
            frames,
            move |f, desktop, _| {
                if f == 0 {
                    desktop.set_layers(layers.clone());
                }
                desktop.handle_input(InputEvent::PointerMotion {
                    x: 600.0 + f64::from(f),
                    y: 400.0,
                });
            },
        );
    }
    {
        let mut scene = Scene::new();
        scene.window(384, 136, 1152, 781, GlassKind::Read);
        measure(
            "full redraw (accent change)",
            frames,
            move |f, desktop, _| {
                if f == 0 {
                    desktop.set_layers(scene.layers());
                }
                desktop.set_accent(Some(if f % 2 == 0 { 0xff30_60c0 } else { 0xffc0_3060 }));
            },
        );
    }
    {
        let mut scene = Scene::new();
        scene.window(384, 136, 1152, 781, GlassKind::Read);
        measure(
            "taskbar commit (shell redraw)",
            frames,
            move |f, desktop, _| {
                if f > 0 {
                    scene.taskbar = vec![0x4020_2020 + f; (W * 48) as usize].into();
                    scene.taskbar_history = scene.taskbar_history.after(Rect {
                        x: 0,
                        y: 0,
                        width: W,
                        height: 48,
                    });
                }
                desktop.set_layers(scene.layers());
            },
        );
    }
    {
        let mut scene = Scene::new();
        scene.window(384, 136, 1152, 781, GlassKind::Onyx);
        measure(
            "terminal scroll (full commit)",
            frames,
            move |f, desktop, _| {
                if f > 0 {
                    let window = &mut scene.windows[0];
                    window.pixels = vec![0x2010_1010 + f; (window.w * window.h) as usize].into();
                    window.history = window.history.after(Rect {
                        x: 0,
                        y: 0,
                        width: window.w,
                        height: window.h,
                    });
                }
                desktop.set_layers(scene.layers());
            },
        );
    }
    {
        let mut scene = Scene::new();
        scene.window(384, 136, 1152, 781, GlassKind::Onyx);
        measure("terminal one-line commit", frames, move |f, desktop, _| {
            if f > 0 {
                let window = &mut scene.windows[0];
                window.pixels = vec![0x2010_1010 + f; (window.w * window.h) as usize].into();
                window.history = window.history.after(Rect {
                    x: 0,
                    y: 700,
                    width: window.w,
                    height: 20,
                });
            }
            desktop.set_layers(scene.layers());
        });
    }
    // The inner server's per-commit copy of a whole surface.
    let surface: Arc<[u32]> = vec![0u32; 1152 * 781].into();
    let started = Instant::now();
    for _ in 0..frames {
        let copy: Arc<[u32]> = Arc::from(&surface[..]);
        std::hint::black_box(copy);
    }
    println!(
        "{:<34} {:7.2} ms",
        "inner commit copy 1152x781",
        started.elapsed().as_secs_f64() * 1000.0 / f64::from(frames)
    );
}
