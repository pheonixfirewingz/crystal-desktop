use crystal_renderer::{
    BlurCache, Canvas, DecorationControl, DecorationLayout, Rect, SoftwareFont, Theme,
};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct SurfaceLayer {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u32]>,
    pub kind: LayerKind,
    pub argb: bool,
    pub decoration: Option<DecorationMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecorationMetadata {
    pub title: String,
    pub app_id: String,
    pub focused: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub hovered_control: Option<DecorationControl>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerKind {
    Wallpaper,
    Desktop,
    Application,
    Subsurface,
    Popup,
    Panel,
    Notification,
    Overlay,
}

pub struct DesktopState {
    pointer_x: f64,
    pointer_y: f64,
    debug_overlay: bool,
    damage_overlay: bool,
    blur_enabled: bool,
    blur_radius: u32,
    blur_cache: BlurCache,
    frames: u64,
    layers: Vec<SurfaceLayer>,
    debug: DebugSnapshot,
    font: Option<SoftwareFont>,
    last_frame_at: Instant,
    frame_time: Duration,
    deterministic_metrics: bool,
    pending_damage: Vec<Rect>,
    output_size: (u32, u32),
    theme: Theme,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugSnapshot {
    pub surface_count: usize,
    pub focused_window: String,
    pub workspace: u8,
    pub protocol_errors: u64,
}

impl DesktopState {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            pointer_x: f64::from(width) / 2.0,
            pointer_y: f64::from(height) / 2.0,
            debug_overlay: false,
            damage_overlay: false,
            blur_enabled: true,
            blur_radius: 8,
            blur_cache: BlurCache::default(),
            frames: 0,
            layers: Vec::new(),
            debug: DebugSnapshot::default(),
            font: SoftwareFont::open_default().ok(),
            last_frame_at: Instant::now(),
            frame_time: Duration::ZERO,
            deterministic_metrics: false,
            pending_damage: vec![Rect {
                x: 0,
                y: 0,
                width,
                height,
            }],
            output_size: (width, height),
            theme: Theme::DARK,
        }
    }
    pub fn set_damage_overlay(&mut self, enabled: bool) {
        if self.damage_overlay != enabled {
            self.damage_overlay = enabled;
            self.invalidate_full();
        }
    }
    pub fn set_debug_overlay(&mut self, enabled: bool) {
        if self.debug_overlay != enabled {
            self.debug_overlay = enabled;
            self.pending_damage.push(Rect {
                x: 12,
                y: 12,
                width: self.output_size.0.min(430),
                height: self.output_size.1.min(132),
            });
        }
    }
    pub fn set_deterministic_metrics(&mut self, enabled: bool) {
        self.deterministic_metrics = enabled;
    }
    pub fn set_blur_enabled(&mut self, enabled: bool) {
        if self.blur_enabled != enabled {
            self.blur_enabled = enabled;
            self.blur_cache.clear();
            self.invalidate_full();
        }
    }
    pub fn set_blur_radius(&mut self, radius: u32) {
        let radius = radius.min(64);
        if self.blur_radius != radius {
            self.blur_radius = radius;
            self.blur_cache.clear();
            self.invalidate_full();
        }
    }
    pub fn set_light_theme(&mut self, light: bool) {
        let theme = if light { Theme::LIGHT } else { Theme::DARK };
        if self.theme != theme {
            self.theme = theme;
            self.invalidate_full();
        }
    }
    pub fn blur_cache_hits(&self) -> u64 {
        self.blur_cache.hits()
    }
    pub fn set_layers(&mut self, layers: Vec<SurfaceLayer>) {
        let count = self.layers.len().max(layers.len());
        for index in 0..count {
            let old = self.layers.get(index);
            let new = layers.get(index);
            if !matches!((old, new), (Some(old), Some(new)) if same_layer(old, new)) {
                if let Some(layer) = old {
                    self.pending_damage.push(layer_damage(layer));
                }
                if let Some(layer) = new {
                    self.pending_damage.push(layer_damage(layer));
                }
            }
        }
        self.layers = layers;
    }
    pub fn set_debug_snapshot(&mut self, debug: DebugSnapshot) {
        if self.debug != debug && self.debug_overlay {
            self.pending_damage.push(Rect {
                x: 12,
                y: 12,
                width: self.output_size.0.min(430),
                height: self.output_size.1.min(132),
            });
        }
        self.debug = debug;
    }
    fn invalidate_full(&mut self) {
        self.pending_damage.push(Rect {
            x: 0,
            y: 0,
            width: self.output_size.0,
            height: self.output_size.1,
        });
    }
    pub fn handle_input(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::PointerMotion { x, y } => {
                self.pending_damage.push(Rect {
                    x: self.pointer_x as i32,
                    y: self.pointer_y as i32,
                    width: 10,
                    height: 16,
                });
                self.pointer_x = x;
                self.pointer_y = y;
                self.pending_damage.push(Rect {
                    x: x as i32,
                    y: y as i32,
                    width: 10,
                    height: 16,
                });
            }
            InputEvent::Key {
                key: 88,
                pressed: true,
            } => self.set_debug_overlay(!self.debug_overlay),
            InputEvent::Close => return false,
            _ => {}
        }
        true
    }
    pub fn render<B: Backend>(&mut self, backend: &mut B) -> io::Result<bool> {
        let now = Instant::now();
        self.frame_time = now.saturating_duration_since(self.last_frame_at);
        self.last_frame_at = now;
        let (w, h) = backend.size();
        if self.output_size != (w, h) {
            self.output_size = (w, h);
            self.invalidate_full();
        }
        if self.debug_overlay && self.pending_damage.is_empty() {
            self.pending_damage.push(Rect {
                x: 12,
                y: 12,
                width: w.min(430),
                height: h.min(132),
            });
        }
        if self.pending_damage.is_empty() {
            return Ok(false);
        }
        let damage = coalesce_damage(std::mem::take(&mut self.pending_damage), w, h);
        let buffer_age = backend.buffer_age();
        let mut decoration_labels = Vec::new();
        let mut canvas = Canvas::new(backend.framebuffer(), w, h);
        canvas.fill(
            Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            self.theme.base,
        );
        canvas.fill(
            Rect {
                x: 0,
                y: h.saturating_sub(48) as i32,
                width: w,
                height: h.min(48),
            },
            self.theme.surface_1,
        );
        for layer in &self.layers {
            let x = layer.x;
            let y = layer.y;
            if layer.kind == LayerKind::Overlay && self.blur_enabled && self.blur_radius > 0 {
                canvas.blur(
                    Rect {
                        x,
                        y,
                        width: layer.width,
                        height: layer.height,
                    },
                    Theme::BLUR_LARGE,
                    &mut self.blur_cache,
                );
            }
            if layer.kind == LayerKind::Panel && self.blur_enabled && self.blur_radius > 0 {
                canvas.blur(
                    Rect {
                        x,
                        y,
                        width: layer.width,
                        height: layer.height,
                    },
                    self.blur_radius,
                    &mut self.blur_cache,
                );
            }
            if layer.kind == LayerKind::Application {
                let metadata = layer.decoration.as_ref();
                let focused = metadata.is_some_and(|value| value.focused);
                let maximized = metadata.is_some_and(|value| value.maximized);
                let decoration = DecorationLayout::new(
                    Rect {
                        x,
                        y,
                        width: layer.width,
                        height: layer.height,
                    },
                    maximized,
                );
                if focused {
                    canvas.shadow(
                        decoration.frame,
                        Theme::WINDOW_RADIUS,
                        24,
                        (0, 0),
                        self.theme.accent_glow,
                    );
                }
                canvas.shadow(
                    decoration.frame,
                    Theme::WINDOW_RADIUS,
                    14,
                    (0, 6),
                    0x7000_0000,
                );
                canvas.rounded_fill(
                    decoration.titlebar,
                    if maximized { 0 } else { Theme::WINDOW_RADIUS },
                    self.theme.surface_2,
                );
                canvas.fill(
                    Rect {
                        x: decoration.titlebar.x,
                        y: decoration.titlebar.y + 27,
                        width: decoration.titlebar.width,
                        height: 1,
                    },
                    self.theme.border_dim,
                );
                canvas.rounded_fill(
                    Rect {
                        x: decoration.titlebar.x + 8,
                        y: decoration.titlebar.y + 6,
                        width: 16,
                        height: 16,
                    },
                    4,
                    self.theme.accent,
                );
                for (rect, control, color) in [
                    (
                        decoration.minimize,
                        DecorationControl::Minimize,
                        self.theme.warning,
                    ),
                    (
                        decoration.maximize,
                        DecorationControl::Maximize,
                        self.theme.success,
                    ),
                    (decoration.close, DecorationControl::Close, self.theme.error),
                ] {
                    canvas.rounded_fill(
                        rect,
                        4,
                        if metadata.and_then(|m| m.hovered_control) == Some(control) {
                            color
                        } else {
                            self.theme.glass
                        },
                    );
                }
                // Compact vector-like control glyphs remain crisp in headless captures.
                canvas.fill(
                    Rect {
                        x: decoration.minimize.x + 7,
                        y: decoration.minimize.y + 13,
                        width: 8,
                        height: 1,
                    },
                    self.theme.text_secondary,
                );
                canvas.rounded_border(
                    Rect {
                        x: decoration.maximize.x + 7,
                        y: decoration.maximize.y + 7,
                        width: 8,
                        height: 8,
                    },
                    1,
                    1,
                    self.theme.text_secondary,
                );
                let close_color = if focused {
                    self.theme.text_primary
                } else {
                    self.theme.text_disabled
                };
                for offset in 0..7i32 {
                    canvas.fill(
                        Rect {
                            x: decoration.close.x + 8 + offset,
                            y: decoration.close.y + 8 + offset,
                            width: 1,
                            height: 1,
                        },
                        close_color,
                    );
                    canvas.fill(
                        Rect {
                            x: decoration.close.x + 14 - offset,
                            y: decoration.close.y + 8 + offset,
                            width: 1,
                            height: 1,
                        },
                        close_color,
                    );
                }
                if let Some(metadata) = metadata {
                    let title_x = decoration.titlebar.x + 30;
                    let max_chars = ((decoration.minimize.x - title_x - 4).max(0) / 7) as usize;
                    let title = metadata.title.chars().take(max_chars).collect::<String>();
                    decoration_labels.push((
                        title_x,
                        decoration.titlebar.y + 7,
                        title,
                        if focused {
                            self.theme.text_primary
                        } else {
                            self.theme.text_disabled
                        },
                    ));
                }
            }
            if layer.argb {
                canvas.blit_argb(x, y, layer.width, layer.height, &layer.pixels);
            } else {
                canvas.blit_xrgb(x, y, layer.width, layer.height, &layer.pixels);
            }
            if layer.kind == LayerKind::Application {
                let metadata = layer.decoration.as_ref();
                let focused = metadata.is_some_and(|value| value.focused);
                let decoration = DecorationLayout::new(
                    Rect {
                        x,
                        y,
                        width: layer.width,
                        height: layer.height,
                    },
                    metadata.is_some_and(|value| value.maximized),
                );
                canvas.rounded_border(
                    decoration.frame,
                    Theme::WINDOW_RADIUS,
                    if focused { 2 } else { 1 },
                    if focused {
                        self.theme.accent
                    } else {
                        self.theme.border
                    },
                );
            }
        }
        let x = (self.pointer_x as i32).clamp(0, w.saturating_sub(1) as i32);
        let y = (self.pointer_y as i32).clamp(0, h.saturating_sub(1) as i32);
        canvas.fill(
            Rect {
                x,
                y,
                width: 3.min(w),
                height: 16.min(h),
            },
            self.theme.accent,
        );
        canvas.fill(
            Rect {
                x,
                y,
                width: 10.min(w),
                height: 3.min(h),
            },
            self.theme.accent,
        );
        if self.debug_overlay {
            canvas.blend(
                Rect {
                    x: 12,
                    y: 12,
                    width: w.min(430),
                    height: h.min(132),
                },
                0xc012141f,
            );
        }
        if self.damage_overlay {
            for rect in &damage {
                canvas.blend(*rect, 0x1800d4ff);
            }
        }
        let damaged_pixels = damage
            .iter()
            .map(|rect| u64::from(rect.width) * u64::from(rect.height))
            .sum::<u64>();
        drop(canvas);
        if let Some(font) = self.font.as_mut() {
            for (x, y, title, color) in decoration_labels {
                font.draw(backend.framebuffer(), w, h, x, y, &title, color, 12);
            }
        }
        if self.debug_overlay
            && let Some(font) = self.font.as_mut()
        {
            let milliseconds = if self.deterministic_metrics {
                16.67
            } else {
                self.frame_time.as_secs_f64() * 1000.0
            };
            let fps = if self.deterministic_metrics {
                60.0
            } else if self.frame_time.is_zero() {
                0.0
            } else {
                1.0 / self.frame_time.as_secs_f64()
            };
            let lines = [
                format!("FPS {fps:.1}   FRAME {milliseconds:.2} MS"),
                format!("DAMAGE {damaged_pixels} PX   BUFFER AGE {buffer_age}"),
                format!(
                    "SURFACES {}   PROTOCOL ERRORS {}",
                    self.debug.surface_count, self.debug.protocol_errors
                ),
                format!(
                    "WORKSPACE {}   FOCUS {}",
                    self.debug.workspace + 1,
                    self.debug.focused_window
                ),
            ];
            for (index, line) in lines.iter().enumerate() {
                font.draw(
                    backend.framebuffer(),
                    w,
                    h,
                    24,
                    22 + index as i32 * 25,
                    line,
                    0xffdce5f3,
                    16,
                );
            }
        }
        let timestamp = backend.monotonic();
        backend.present(&damage, timestamp)?;
        self.frames += 1;
        Ok(true)
    }
}

fn same_layer(left: &SurfaceLayer, right: &SurfaceLayer) -> bool {
    left.x == right.x
        && left.y == right.y
        && left.width == right.width
        && left.height == right.height
        && left.kind == right.kind
        && left.argb == right.argb
        && left.decoration == right.decoration
        && Arc::ptr_eq(&left.pixels, &right.pixels)
}

fn layer_damage(layer: &SurfaceLayer) -> Rect {
    if layer.kind == LayerKind::Application {
        Rect {
            x: layer.x - 20,
            y: layer.y - 48,
            width: layer.width.saturating_add(40),
            height: layer.height.saturating_add(68),
        }
    } else {
        Rect {
            x: layer.x,
            y: layer.y,
            width: layer.width,
            height: layer.height,
        }
    }
}

fn coalesce_damage(damage: Vec<Rect>, width: u32, height: u32) -> Vec<Rect> {
    let bounds = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut result = Vec::<Rect>::new();
    for rect in damage.into_iter().filter_map(|rect| rect.intersect(bounds)) {
        let mut merged = rect;
        let mut index = 0;
        while index < result.len() {
            if result[index].intersect(merged).is_some() {
                let other = result.remove(index);
                let left = other.x.min(merged.x);
                let top = other.y.min(merged.y);
                let right = (other.x + other.width as i32).max(merged.x + merged.width as i32);
                let bottom = (other.y + other.height as i32).max(merged.y + merged.height as i32);
                merged = Rect {
                    x: left,
                    y: top,
                    width: (right - left) as u32,
                    height: (bottom - top) as u32,
                };
            } else {
                index += 1;
            }
        }
        result.push(merged);
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    PointerMotion {
        x: f64,
        y: f64,
    },
    PointerButton {
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        axis: u32,
        value: f64,
    },
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    RepeatInfo {
        rate: i32,
        delay_ms: i32,
    },
    Focus(bool),
    Close,
}

pub trait Backend {
    fn size(&self) -> (u32, u32);
    fn resize(&mut self, width: u32, height: u32) -> io::Result<()>;
    fn framebuffer(&mut self) -> &mut [u32];
    fn present(&mut self, damage: &[Rect], timestamp: Duration) -> io::Result<()>;
    fn poll_event(&mut self) -> io::Result<Option<InputEvent>>;
    fn scale(&self) -> u32 {
        1
    }
    fn monotonic(&self) -> Duration;
    fn buffer_age(&self) -> u32 {
        0
    }
}

pub struct HeadlessBackend {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    started: Instant,
    frames: u64,
    last_damage: Vec<Rect>,
}
impl HeadlessBackend {
    pub fn new(width: u32, height: u32) -> io::Result<Self> {
        validate_size(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
            started: Instant::now(),
            frames: 0,
            last_damage: Vec::new(),
        })
    }
    pub fn frames(&self) -> u64 {
        self.frames
    }
    pub fn last_damage(&self) -> &[Rect] {
        &self.last_damage
    }
    pub fn capture_ppm(&self, path: &Path) -> io::Result<()> {
        write_ppm(path, &self.pixels, self.width, self.height)
    }
}

pub fn write_ppm(path: &Path, pixels: &[u32], width: u32, height: u32) -> io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(path)?;
    write!(file, "P6\n{width} {height}\n255\n")?;
    for pixel in pixels {
        file.write_all(&[
            ((pixel >> 16) & 255) as u8,
            ((pixel >> 8) & 255) as u8,
            (pixel & 255) as u8,
        ])?;
    }
    Ok(())
}
impl Backend for HeadlessBackend {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn resize(&mut self, w: u32, h: u32) -> io::Result<()> {
        validate_size(w, h)?;
        self.width = w;
        self.height = h;
        self.pixels.resize(w as usize * h as usize, 0);
        Ok(())
    }
    fn framebuffer(&mut self) -> &mut [u32] {
        &mut self.pixels
    }
    fn present(&mut self, damage: &[Rect], _: Duration) -> io::Result<()> {
        self.frames += 1;
        self.last_damage = damage.to_vec();
        Ok(())
    }
    fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
        Ok(None)
    }
    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }
}
fn validate_size(w: u32, h: u32) -> io::Result<()> {
    let len = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "output size overflow"))?;
    if w == 0 || h == 0 || len > 268_435_456 {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid output size",
        ))
    } else {
        Ok(())
    }
}

pub fn render_desktop<B: Backend>(backend: &mut B) -> io::Result<()> {
    let (w, h) = backend.size();
    DesktopState::new(w, h).render(backend).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deterministic_headless_frame() {
        let mut b = HeadlessBackend::new(64, 64).unwrap();
        render_desktop(&mut b).unwrap();
        assert_eq!(b.frames(), 1);
        assert_eq!(b.framebuffer()[0], 0xff0a0b0f);
        assert_eq!(b.framebuffer()[63 * 64], 0xff1a1d2e);
    }

    #[test]
    fn panel_blur_reuses_cache_for_unchanged_underlying_content() {
        let wallpaper = (0..64u32)
            .map(|index| 0xff000000 | ((index * 3) << 16) | ((index * 2) << 8) | index)
            .collect::<Vec<_>>();
        let panel = vec![0x80080808; 8 * 4];
        let mut desktop = DesktopState::new(8, 8);
        desktop.set_layers(vec![
            SurfaceLayer {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
                pixels: wallpaper.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
            },
            SurfaceLayer {
                x: 0,
                y: 4,
                width: 8,
                height: 4,
                pixels: panel.into(),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
            },
        ]);
        let mut backend = HeadlessBackend::new(8, 8).unwrap();
        assert!(desktop.render(&mut backend).unwrap());
        assert!(!desktop.render(&mut backend).unwrap());
        assert_eq!(backend.frames(), 1);
        desktop.handle_input(InputEvent::PointerMotion { x: 1.0, y: 1.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.blur_cache_hits(), 1);
        assert!(
            backend
                .last_damage()
                .iter()
                .map(|rect| rect.width * rect.height)
                .sum::<u32>()
                < 64
        );
    }
}
