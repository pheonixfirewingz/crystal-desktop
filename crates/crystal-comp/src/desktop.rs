use crystal_renderer::{
    BlurCache, Canvas, CornerRadii, DecorationControl, DecorationLayout, GlassCache, GlassMask,
    GlassRegion, InnerStroke, Rect, Side, SoftwareFont, Theme, ThemeWire, Tokens, icon,
};
use crystal_sys::fd::{BorrowedFd, OwnedFd};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct SurfaceLayer {
    pub client_id: u64,
    pub surface_id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u32]>,
    pub kind: LayerKind,
    pub argb: bool,
    pub decoration: Option<DecorationMetadata>,
    pub glass_regions: Arc<[GlassRegion]>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
    glass_cache: GlassCache,
    glass_cache_dirty: bool,
    frames: u64,
    layers: Vec<SurfaceLayer>,
    debug: DebugSnapshot,
    font: Option<SoftwareFont>,
    last_frame_at: Instant,
    frame_time: Duration,
    deterministic_metrics: bool,
    pending_damage: Vec<Rect>,
    output_size: (u32, u32),
    output_scale: u32,
    accent: Option<u32>,
    overall_luma: f32,
    previous_side: Option<Side>,
    tokens: Tokens,
    surface_lumas: HashMap<(u64, u32), f32>,
    surface_sides: HashMap<(u64, u32), Side>,
    surface_tokens: HashMap<(u64, u32), Tokens>,
    surface_wires: HashMap<(u64, u32), ThemeWire>,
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
        let tokens = Tokens::default();
        Self {
            pointer_x: f64::from(width) / 2.0,
            pointer_y: f64::from(height) / 2.0,
            debug_overlay: false,
            damage_overlay: false,
            blur_enabled: true,
            blur_radius: Theme::BLUR_RADIUS,
            blur_cache: BlurCache::default(),
            glass_cache: GlassCache::default(),
            glass_cache_dirty: true,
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
            output_scale: 1,
            accent: None,
            overall_luma: tokens.luma,
            previous_side: None,
            tokens,
            surface_lumas: HashMap::new(),
            surface_sides: HashMap::new(),
            surface_tokens: HashMap::new(),
            surface_wires: HashMap::new(),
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
            self.glass_cache_dirty = true;
            self.ensure_glass_cache_and_theme();
            self.invalidate_full();
        }
    }
    pub fn set_blur_radius(&mut self, radius: u32) {
        let radius = radius.min(64);
        if self.blur_radius != radius {
            self.blur_radius = radius;
            self.blur_cache.clear();
            self.glass_cache_dirty = true;
            self.ensure_glass_cache_and_theme();
            self.invalidate_full();
        }
    }
    pub fn set_accent(&mut self, accent: Option<u32>) {
        let accent = accent.map(|rgb| rgb & 0xff_ffff);
        if self.accent != accent {
            self.accent = accent;
            self.recompute_theme();
        }
    }
    pub fn set_output_geometry(&mut self, width: u32, height: u32, scale: u32) {
        let scale = scale.max(1);
        if self.output_size != (width, height) || self.output_scale != scale {
            self.output_size = (width, height);
            self.output_scale = scale;
            self.blur_cache.clear();
            self.glass_cache_dirty = true;
            self.ensure_glass_cache_and_theme();
            self.invalidate_full();
        }
    }
    pub fn tokens(&self) -> Tokens {
        self.tokens
    }
    pub fn theme_wire(&self) -> ThemeWire {
        ThemeWire::from_tokens(&self.tokens)
    }
    pub fn surface_theme_wires(&self) -> HashMap<(u64, u32), ThemeWire> {
        self.surface_wires.clone()
    }
    pub fn overall_luma(&self) -> f32 {
        self.overall_luma
    }
    pub fn surface_luma(&self, client_id: u64, surface_id: u32) -> Option<f32> {
        self.surface_lumas.get(&(client_id, surface_id)).copied()
    }
    pub fn glass_cache_rebuilds(&self) -> u64 {
        self.glass_cache.rebuilds()
    }
    pub fn glass_cache_hits(&self) -> u64 {
        self.glass_cache.hits()
    }
    /// Damage is queued that no presented frame contains yet.
    pub fn has_pending_damage(&self) -> bool {
        !self.pending_damage.is_empty()
    }
    pub fn blur_cache_hits(&self) -> u64 {
        self.blur_cache.hits()
    }
    pub fn set_layers(&mut self, layers: Vec<SurfaceLayer>) {
        let wallpaper_changed = match (
            self.layers.iter().find(|l| l.kind == LayerKind::Wallpaper),
            layers.iter().find(|l| l.kind == LayerKind::Wallpaper),
        ) {
            (Some(old), Some(new)) => {
                old.x != new.x
                    || old.y != new.y
                    || old.width != new.width
                    || old.height != new.height
                    || !Arc::ptr_eq(&old.pixels, &new.pixels)
            }
            (None, None) => false,
            _ => true,
        };
        let mut layers_changed = false;
        let count = self.layers.len().max(layers.len());
        for index in 0..count {
            let old = self.layers.get(index);
            let new = layers.get(index);
            if !matches!((old, new), (Some(old), Some(new)) if same_layer(old, new)) {
                layers_changed = true;
                if let Some(layer) = old {
                    self.pending_damage.push(layer_damage(layer));
                }
                if let Some(layer) = new {
                    self.pending_damage.push(layer_damage(layer));
                }
            }
        }
        self.layers = layers;
        if wallpaper_changed {
            self.glass_cache_dirty = true;
        }
        if layers_changed || self.glass_cache_dirty {
            self.ensure_glass_cache_and_theme();
        }
    }
    fn ensure_glass_cache_and_theme(&mut self) {
        if self.glass_cache_dirty {
            if let Some(wallpaper) = self.layers.iter().find(|l| l.kind == LayerKind::Wallpaper) {
                let effective_radius = if self.blur_enabled {
                    self.blur_radius
                } else {
                    0
                };
                self.glass_cache.rebuild(
                    &wallpaper.pixels,
                    wallpaper.width,
                    wallpaper.height,
                    effective_radius,
                    self.output_scale,
                );
                if self.glass_cache.is_valid() {
                    self.overall_luma = self.glass_cache.overall_luma();
                }
            } else {
                self.glass_cache.clear();
            }
            self.glass_cache_dirty = false;
        }
        self.recompute_theme();
    }
    fn recompute_theme(&mut self) {
        let glass_on = self.blur_enabled && self.blur_radius > 0;
        let next = Tokens::derive(self.overall_luma, self.previous_side, self.accent, glass_on);
        if self.glass_cache.is_valid() {
            self.previous_side = Some(next.side);
        }
        if !self.tokens.visual_eq(&next) {
            self.tokens = next;
            self.invalidate_full();
        } else if self.tokens != next {
            self.tokens = next;
        }

        let mut present = Vec::new();
        for layer in &self.layers {
            if !matches!(
                layer.kind,
                LayerKind::Panel
                    | LayerKind::Overlay
                    | LayerKind::Notification
                    | LayerKind::Desktop
            ) {
                continue;
            }
            let key = (layer.client_id, layer.surface_id);
            present.push(key);
            let local_luma = if self.glass_cache.is_valid() {
                self.glass_cache.mean_luma(layer_rect(layer))
            } else {
                self.overall_luma
            };
            self.surface_lumas.insert(key, local_luma);
            let prev = self.surface_sides.get(&key).copied().or(self.previous_side);
            let local_tokens = Tokens::derive(local_luma, prev, self.accent, glass_on);
            self.surface_sides.insert(key, local_tokens.side);
            let should_update = self
                .surface_tokens
                .get(&key)
                .is_none_or(|existing| !existing.visual_eq(&local_tokens));
            if should_update {
                self.surface_tokens.insert(key, local_tokens);
                self.surface_wires
                    .insert(key, ThemeWire::from_tokens(&local_tokens));
            }
        }
        self.surface_lumas.retain(|key, _| present.contains(key));
        self.surface_sides.retain(|key, _| present.contains(key));
        self.surface_tokens.retain(|key, _| present.contains(key));
        self.surface_wires.retain(|key, _| present.contains(key));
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
                self.pending_damage.push(icon::cursor_bounds(
                    self.pointer_x as i32,
                    self.pointer_y as i32,
                    1.0,
                ));
                self.pointer_x = x;
                self.pointer_y = y;
                self.pending_damage
                    .push(icon::cursor_bounds(x as i32, y as i32, 1.0));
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
    /// Composes pending damage and presents it. Returns `false` without
    /// touching the backend when nothing changed or the previous frame is
    /// still in flight; the damage then stays queued for the next call.
    pub fn render<B: Backend>(&mut self, backend: &mut B) -> io::Result<bool> {
        if backend.frame_pending() || !backend.output_active() {
            return Ok(false);
        }
        let (w, h) = backend.size();
        let scale = backend.scale().max(1);
        if self.output_size != (w, h) || self.output_scale != scale {
            self.set_output_geometry(w, h, scale);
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
        let now = Instant::now();
        self.frame_time = now.saturating_duration_since(self.last_frame_at);
        self.last_frame_at = now;
        let live_blur_regions = self.collect_live_blur_regions();
        let damage = expand_for_blur(
            coalesce_damage(std::mem::take(&mut self.pending_damage), w, h),
            &live_blur_regions,
            w,
            h,
        );
        let buffer_age = backend.buffer_age();
        let labels = self.decoration_labels();
        let mut canvas = Canvas::new(backend.framebuffer(), w, h);
        for rect in &damage {
            canvas.set_clip(*rect);
            self.compose(&mut canvas);
        }
        drop(canvas);
        let damaged_pixels = damage
            .iter()
            .map(|rect| u64::from(rect.width) * u64::from(rect.height))
            .sum::<u64>();
        if let Some(font) = self.font.as_mut() {
            for rect in &damage {
                for (x, y, title, color) in &labels {
                    font.draw_clipped(
                        backend.framebuffer(),
                        w,
                        h,
                        *rect,
                        *x,
                        *y,
                        title,
                        *color,
                        13,
                    );
                }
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
            let panel = Rect {
                x: 12,
                y: 12,
                width: w.min(430),
                height: h.min(132),
            };
            let text_color = self.tokens.text;
            for (index, line) in lines.iter().enumerate() {
                font.draw_clipped(
                    backend.framebuffer(),
                    w,
                    h,
                    panel,
                    24,
                    22 + index as i32 * 25,
                    line,
                    text_color,
                    16,
                );
            }
        }
        let timestamp = backend.monotonic();
        backend.present(&damage, timestamp)?;
        self.frames += 1;
        Ok(true)
    }

    /// Collects frosted regions that cannot use the static wallpaper
    /// [`GlassCache`] (either the cache is absent or another non-wallpaper
    /// layer lies underneath), because live ¼-scale blur reads neighboring
    /// framebuffer pixels and must recompose whole when touched by damage.
    fn collect_live_blur_regions(&self) -> Vec<Rect> {
        if !self.blur_enabled || self.blur_radius == 0 {
            return Vec::new();
        }
        let cache_valid = self.glass_cache.is_valid();
        let mut regions = Vec::new();
        for (idx, layer) in self.layers.iter().enumerate() {
            let bounds = layer_rect(layer);
            if layer.kind == LayerKind::Application {
                let maximized = layer.decoration.as_ref().is_some_and(|d| d.maximized);
                let titlebar = DecorationLayout::new(bounds, maximized).titlebar;
                if !cache_valid || has_non_wallpaper_underneath(&self.layers, idx, titlebar) {
                    regions.push(titlebar);
                }
            } else if matches!(
                layer.kind,
                LayerKind::Panel | LayerKind::Overlay | LayerKind::Notification
            ) && layer.argb
                && layer.glass_regions.is_empty()
                && (!cache_valid || has_non_wallpaper_underneath(&self.layers, idx, bounds))
            {
                regions.push(bounds);
            }
            for region in layer.glass_regions.iter() {
                let global = Rect {
                    x: layer.x + region.rect.x,
                    y: layer.y + region.rect.y,
                    width: region.rect.width,
                    height: region.rect.height,
                };
                if let Some(clipped) = global.intersect(bounds)
                    && (!cache_valid || has_non_wallpaper_underneath(&self.layers, idx, clipped))
                {
                    regions.push(clipped);
                }
            }
        }
        regions
    }

    fn decoration_labels(&self) -> Vec<(i32, i32, String, u32)> {
        self.layers
            .iter()
            .filter(|layer| layer.kind == LayerKind::Application)
            .filter_map(|layer| {
                let metadata = layer.decoration.as_ref()?;
                let decoration = DecorationLayout::new(layer_rect(layer), metadata.maximized);
                let title_x = decoration.titlebar.x + 14;
                let available = (decoration.minimize.x - title_x - 8).max(0);
                let max_chars = (available / 7) as usize;
                Some((
                    title_x,
                    decoration.titlebar.y + (decoration.titlebar.height as i32 - 16) / 2,
                    metadata.title.chars().take(max_chars).collect(),
                    if metadata.focused {
                        self.tokens.text
                    } else {
                        self.tokens.text_2
                    },
                ))
            })
            .collect()
    }

    /// Draws the whole scene, limited by the canvas clip.
    fn compose(&mut self, canvas: &mut Canvas<'_>) {
        let (w, h) = self.output_size;
        let tokens = self.tokens;
        canvas.fill(
            Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            tokens.window,
        );
        let clip = canvas.clip();
        let blur = self.blur_enabled && self.blur_radius > 0;
        for (idx, layer) in self.layers.iter().enumerate() {
            let rect = layer_rect(layer);
            if layer_damage(layer).intersect(clip).is_none() {
                continue;
            }
            if layer.kind == LayerKind::Application {
                let fallback = DecorationMetadata::default();
                let metadata = layer.decoration.as_ref().unwrap_or(&fallback);
                let decoration = DecorationLayout::new(rect, metadata.maximized);
                let radius = if metadata.maximized {
                    0
                } else {
                    Theme::WINDOW_RADIUS
                };
                let titlebar_under =
                    has_non_wallpaper_underneath(&self.layers, idx, decoration.titlebar);
                draw_window_chrome(
                    canvas,
                    &tokens,
                    &decoration,
                    metadata,
                    radius,
                    blur.then_some(self.blur_radius),
                    &mut self.blur_cache,
                    &mut self.glass_cache,
                    titlebar_under,
                );
                if blur {
                    for region in layer.glass_regions.iter() {
                        let global = Rect {
                            x: layer.x + region.rect.x,
                            y: layer.y + region.rect.y,
                            width: region.rect.width,
                            height: region.rect.height,
                        };
                        if let Some(target) = global.intersect(rect) {
                            let touching_top = target.y == rect.y;
                            let touching_left = target.x == rect.x;
                            let touching_right =
                                target.x + target.width as i32 == rect.x + rect.width as i32;
                            let touching_bottom =
                                target.y + target.height as i32 == rect.y + rect.height as i32;
                            let radii = CornerRadii::new(
                                if touching_top && touching_left {
                                    0.0
                                } else {
                                    region.radius as f32
                                },
                                if touching_top && touching_right {
                                    0.0
                                } else {
                                    region.radius as f32
                                },
                                if touching_bottom && touching_right && radius > 0 {
                                    region.radius.max(radius) as f32
                                } else {
                                    region.radius as f32
                                },
                                if touching_bottom && touching_left && radius > 0 {
                                    region.radius.max(radius) as f32
                                } else {
                                    region.radius as f32
                                },
                            );
                            let mask = GlassMask::Corners(radii);
                            if !has_non_wallpaper_underneath(&self.layers, idx, target)
                                && self.glass_cache.is_valid()
                            {
                                canvas.glass_backdrop_from_cache(
                                    target,
                                    mask,
                                    &mut self.glass_cache,
                                );
                            } else {
                                canvas.glass_backdrop(
                                    target,
                                    self.blur_radius,
                                    mask,
                                    &mut self.blur_cache,
                                );
                            }
                        }
                    }
                }
                canvas.blit_window(
                    layer.x,
                    layer.y,
                    layer.width,
                    layer.height,
                    &layer.pixels,
                    layer.argb,
                    radius,
                );
                if !metadata.maximized {
                    canvas.rounded_border(decoration.frame, radius, 1, tokens.edge);
                }
                continue;
            }
            if blur {
                if !layer.glass_regions.is_empty() {
                    for region in layer.glass_regions.iter() {
                        let global = Rect {
                            x: layer.x + region.rect.x,
                            y: layer.y + region.rect.y,
                            width: region.rect.width,
                            height: region.rect.height,
                        };
                        if let Some(target) = global.intersect(rect) {
                            let mask =
                                GlassMask::Corners(CornerRadii::uniform(region.radius as f32));
                            if !has_non_wallpaper_underneath(&self.layers, idx, target)
                                && self.glass_cache.is_valid()
                            {
                                canvas.glass_backdrop_from_cache(
                                    target,
                                    mask,
                                    &mut self.glass_cache,
                                );
                            } else {
                                canvas.glass_backdrop(
                                    target,
                                    self.blur_radius,
                                    mask,
                                    &mut self.blur_cache,
                                );
                            }
                        }
                    }
                } else if matches!(
                    layer.kind,
                    LayerKind::Panel | LayerKind::Overlay | LayerKind::Notification
                ) && layer.argb
                {
                    let mask = GlassMask::Alpha(&layer.pixels);
                    if !has_non_wallpaper_underneath(&self.layers, idx, rect)
                        && self.glass_cache.is_valid()
                    {
                        canvas.glass_backdrop_from_cache(rect, mask, &mut self.glass_cache);
                    } else {
                        canvas.glass_backdrop(rect, self.blur_radius, mask, &mut self.blur_cache);
                    }
                }
            }
            if layer.argb {
                canvas.blit_argb(layer.x, layer.y, layer.width, layer.height, &layer.pixels);
            } else {
                canvas.blit_xrgb(layer.x, layer.y, layer.width, layer.height, &layer.pixels);
            }
        }
        icon::cursor(canvas, self.pointer_x as i32, self.pointer_y as i32, 1.0);
        if self.debug_overlay {
            canvas.blend(
                Rect {
                    x: 12,
                    y: 12,
                    width: w.min(430),
                    height: h.min(132),
                },
                tokens.window_onyx,
            );
        }
        if self.damage_overlay {
            canvas.blend(
                clip,
                crystal_renderer::rgba(tokens.accent & 0xff_ffff, 0x24),
            );
        }
    }
}

fn has_non_wallpaper_underneath(layers: &[SurfaceLayer], layer_idx: usize, region: Rect) -> bool {
    layers[..layer_idx].iter().any(|under| {
        under.kind != LayerKind::Wallpaper && layer_damage(under).intersect(region).is_some()
    })
}

fn layer_rect(layer: &SurfaceLayer) -> Rect {
    Rect {
        x: layer.x,
        y: layer.y,
        width: layer.width,
        height: layer.height,
    }
}

/// Server-side window chrome drawn beneath the client buffer: shadow, the
/// frosted title bar, and the Windows-style controls on the right.
#[allow(clippy::too_many_arguments)]
fn draw_window_chrome(
    canvas: &mut Canvas<'_>,
    tokens: &Tokens,
    decoration: &DecorationLayout,
    metadata: &DecorationMetadata,
    radius: u32,
    blur: Option<u32>,
    cache: &mut BlurCache,
    glass_cache: &mut GlassCache,
    titlebar_under: bool,
) {
    if !metadata.maximized {
        let shadow = if metadata.focused {
            tokens.shadow
        } else {
            crystal_renderer::rgba(tokens.shadow & 0xff_ffff, (tokens.shadow >> 24) / 2)
        };
        canvas.shadow(
            decoration.frame,
            radius,
            SHADOW_BLUR,
            (0, SHADOW_OFFSET),
            shadow,
        );
    }
    let titlebar = decoration.titlebar;
    if let Some(blur_radius) = blur {
        let mask = GlassMask::Rounded {
            top: radius,
            bottom: 0,
        };
        if !titlebar_under && glass_cache.is_valid() {
            canvas.glass_backdrop_from_cache(titlebar, mask, glass_cache);
        } else {
            canvas.glass_backdrop(titlebar, blur_radius, mask, cache);
        }
    }
    let tint = tokens.window_glass;
    let tint_rect = Rect {
        height: titlebar.height + radius,
        ..titlebar
    };
    let previous = canvas.clip();
    if let Some(limited) = previous.intersect(titlebar) {
        canvas.set_clip(limited);
        canvas.rounded_fill(tint_rect, radius, tint);
        if radius > 0 {
            canvas.inner_stroke(
                decoration.frame,
                CornerRadii::uniform(radius as f32),
                InnerStroke::Top,
                tokens.rim,
            );
        }
        for (rect, control) in [
            (decoration.minimize, DecorationControl::Minimize),
            (decoration.maximize, DecorationControl::Maximize),
            (decoration.close, DecorationControl::Close),
        ] {
            let hovered = metadata.hovered_control == Some(control);
            if hovered {
                let fill = if control == DecorationControl::Close {
                    tokens.close_hover
                } else {
                    tokens.hover
                };
                if control == DecorationControl::Close && radius > 0 {
                    canvas.rounded_fill_corners(
                        rect,
                        CornerRadii::new(0.0, radius as f32, 0.0, 0.0),
                        fill,
                    );
                } else {
                    canvas.blend(rect, fill);
                }
            }
            let color = if hovered && control == DecorationControl::Close {
                0xffff_ffff
            } else if metadata.focused {
                tokens.text
            } else {
                tokens.text_2
            };
            let glyph = 10;
            let gx = rect.x + (rect.width - glyph) as i32 / 2;
            let gy = rect.y + (rect.height as i32 - glyph as i32) / 2;
            match control {
                DecorationControl::Minimize => icon::minimize(canvas, gx, gy, glyph, color),
                DecorationControl::Maximize if metadata.maximized => {
                    icon::restore(canvas, gx, gy, glyph, color)
                }
                DecorationControl::Maximize => icon::maximize(canvas, gx, gy, glyph, color),
                DecorationControl::Close => icon::close(canvas, gx, gy, glyph, color),
            }
        }
        canvas.set_clip(previous);
    }
}

const SHADOW_BLUR: u32 = 24;
const SHADOW_OFFSET: i32 = 8;

/// Grows damage so every blur region it touches is recomposed whole, since
/// a blur samples everything beneath it.
fn expand_for_blur(mut damage: Vec<Rect>, regions: &[Rect], width: u32, height: u32) -> Vec<Rect> {
    let bounds = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let regions = regions
        .iter()
        .filter_map(|region| region.intersect(bounds))
        .collect::<Vec<_>>();
    loop {
        let mut grown = false;
        for region in &regions {
            let touched = damage.iter().any(|rect| rect.intersect(*region).is_some());
            let covered = damage.iter().any(|rect| contains(*rect, *region));
            if touched && !covered {
                damage.push(*region);
                grown = true;
            }
        }
        if !grown {
            return damage;
        }
        damage = coalesce_damage(damage, width, height);
    }
}

fn contains(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.width as i32 <= outer.x + outer.width as i32
        && inner.y + inner.height as i32 <= outer.y + outer.height as i32
}

fn same_layer(left: &SurfaceLayer, right: &SurfaceLayer) -> bool {
    left.client_id == right.client_id
        && left.surface_id == right.surface_id
        && left.x == right.x
        && left.y == right.y
        && left.width == right.width
        && left.height == right.height
        && left.kind == right.kind
        && left.argb == right.argb
        && left.decoration == right.decoration
        && left.glass_regions == right.glass_regions
        && Arc::ptr_eq(&left.pixels, &right.pixels)
}

/// Everything a layer draws: application layers add the decoration frame
/// (1px border, title bar) and the soft shadow around it.
fn layer_damage(layer: &SurfaceLayer) -> Rect {
    if layer.kind == LayerKind::Application {
        const SIDE: u32 = 1 + SHADOW_BLUR + 1;
        const TOP: u32 = Theme::TITLEBAR_HEIGHT + SIDE;
        const BOTTOM: u32 = SIDE + SHADOW_OFFSET as u32;
        Rect {
            x: layer.x - SIDE as i32,
            y: layer.y - TOP as i32,
            width: layer.width.saturating_add(SIDE * 2),
            height: layer.height.saturating_add(TOP + BOTTOM),
        }
    } else {
        layer_rect(layer)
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
                index = 0;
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

/// An XKB keymap the backend provides for clients (`wl_keyboard.keymap`).
#[derive(Debug)]
pub struct Keymap {
    pub format: u32,
    pub fd: OwnedFd,
    pub size: u32,
}

/// The output and input contract shared by every backend. The compositor
/// core never branches on which backend it drives.
///
/// The compositor loop is event driven: it asks for [`Backend::wait_fds`],
/// sleeps in one `poll` together with its own descriptors, then drains
/// [`Backend::poll_event`]. No backend may busy-poll.
pub trait Backend {
    fn size(&self) -> (u32, u32);
    fn resize(&mut self, width: u32, height: u32) -> io::Result<()>;
    fn framebuffer(&mut self) -> &mut [u32];
    fn present(&mut self, damage: &[Rect], timestamp: Duration) -> io::Result<()>;
    /// Returns the next queued event without blocking.
    fn poll_event(&mut self) -> io::Result<Option<InputEvent>>;
    /// Descriptors whose readability means `poll_event` has work.
    fn wait_fds(&self) -> Vec<BorrowedFd<'_>> {
        Vec::new()
    }
    /// Longest the caller may sleep before calling `poll_event` again even
    /// without descriptor activity (for example an idle-blank deadline).
    fn wake_timeout(&self) -> Option<Duration> {
        None
    }
    /// Work is already buffered in user space, so the caller must not sleep.
    fn has_buffered_work(&self) -> bool {
        false
    }
    /// The last presented frame has not reached the screen yet. Rendering
    /// waits for it, pacing the compositor to the display.
    fn frame_pending(&self) -> bool {
        false
    }
    /// The output is off (blanked, or its session is inactive), so frames
    /// would be wasted.
    fn output_active(&self) -> bool {
        true
    }
    /// A keymap for clients, once available.
    fn take_keymap(&mut self) -> Option<Keymap> {
        None
    }
    fn toggle_fullscreen(&mut self) -> io::Result<()> {
        Ok(())
    }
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
    use crystal_renderer::GlassKind;

    #[test]
    fn deterministic_headless_frame() {
        let mut b = HeadlessBackend::new(64, 64).unwrap();
        render_desktop(&mut b).unwrap();
        assert_eq!(b.frames(), 1);
        let default_win = Tokens::default().window;
        assert_eq!(b.framebuffer()[0], default_win);
        assert_eq!(b.framebuffer()[63 * 64], default_win);
    }

    #[test]
    fn panel_blur_reuses_cache_for_unchanged_underlying_content() {
        let wallpaper = (0..64 * 64u32)
            .map(|index| {
                0xff000000
                    | (((index * 3) & 255) << 16)
                    | (((index * 2) & 255) << 8)
                    | (index & 255)
            })
            .collect::<Vec<_>>();
        let panel = vec![0x80080808; 64 * 16];
        let mut desktop = DesktopState::new(64, 64);
        desktop.set_layers(vec![
            SurfaceLayer {
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 64,
                height: 64,
                pixels: wallpaper.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
            },
            SurfaceLayer {
                client_id: 1,
                surface_id: 2,
                x: 0,
                y: 48,
                width: 64,
                height: 16,
                pixels: panel.into(),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
            },
        ]);
        let mut backend = HeadlessBackend::new(64, 64).unwrap();
        assert!(desktop.render(&mut backend).unwrap());
        assert!(!desktop.render(&mut backend).unwrap());
        assert_eq!(backend.frames(), 1);
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        let hits_after_first = desktop.glass_cache_hits();
        assert!(hits_after_first >= 1);
        desktop.handle_input(InputEvent::PointerMotion { x: 1.0, y: 1.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        desktop.handle_input(InputEvent::PointerMotion { x: 1.0, y: 52.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        assert!(desktop.glass_cache_hits() > hits_after_first);
        assert!(
            backend
                .last_damage()
                .iter()
                .map(|rect| rect.width * rect.height)
                .sum::<u32>()
                < 64 * 64
        );
    }

    fn scene() -> Vec<SurfaceLayer> {
        let wallpaper = (0..128 * 96u32)
            .map(|index| 0xff00_0000 | (index.wrapping_mul(2_654_435_761) >> 8))
            .collect::<Vec<_>>();
        vec![
            SurfaceLayer {
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 96,
                pixels: wallpaper.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
            },
            SurfaceLayer {
                client_id: 2,
                surface_id: 1,
                x: 40,
                y: 42,
                width: 48,
                height: 20,
                pixels: vec![0xff33_6699; 48 * 20].into(),
                kind: LayerKind::Application,
                argb: false,
                decoration: Some(DecorationMetadata {
                    focused: true,
                    ..DecorationMetadata::default()
                }),
                glass_regions: Arc::from([]),
            },
            SurfaceLayer {
                client_id: 1,
                surface_id: 2,
                x: 0,
                y: 82,
                width: 128,
                height: 14,
                pixels: vec![0x6008_0808; 128 * 14].into(),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
            },
        ]
    }

    #[test]
    fn damage_clipped_frames_match_full_redraws() {
        let mut incremental = DesktopState::new(128, 96);
        incremental.set_layers(scene());
        let mut backend = HeadlessBackend::new(128, 96).unwrap();
        incremental.render(&mut backend).unwrap();
        for (x, y) in [(5.0, 5.0), (40.0, 50.0), (40.0, 76.0), (2.0, 30.0)] {
            incremental.handle_input(InputEvent::PointerMotion { x, y });
            assert!(incremental.render(&mut backend).unwrap());
            let damaged = backend
                .last_damage()
                .iter()
                .map(|rect| rect.width * rect.height)
                .sum::<u32>();
            let mut full = DesktopState::new(128, 96);
            full.set_layers(scene());
            full.handle_input(InputEvent::PointerMotion { x, y });
            let mut reference = HeadlessBackend::new(128, 96).unwrap();
            full.render(&mut reference).unwrap();
            assert_eq!(
                backend.framebuffer(),
                reference.framebuffer(),
                "pointer {x},{y}"
            );
            // Touching the panel recomposes its whole blur region, nothing more.
            assert!(damaged < 128 * 96, "pointer {x},{y} damaged {damaged}");
        }
        let mut moved = scene();
        moved[1].x = 10;
        incremental.set_layers(moved.clone());
        incremental.render(&mut backend).unwrap();
        let mut full = DesktopState::new(128, 96);
        full.set_layers(moved);
        full.handle_input(InputEvent::PointerMotion { x: 2.0, y: 30.0 });
        let mut reference = HeadlessBackend::new(128, 96).unwrap();
        full.render(&mut reference).unwrap();
        assert_eq!(backend.framebuffer(), reference.framebuffer());
    }

    fn solid_wallpaper(width: u32, height: u32, color: u32) -> SurfaceLayer {
        SurfaceLayer {
            client_id: 1,
            surface_id: 1,
            x: 0,
            y: 0,
            width,
            height,
            pixels: vec![color; width as usize * height as usize].into(),
            kind: LayerKind::Wallpaper,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
        }
    }

    #[test]
    fn glass_cache_rebuilds_only_on_wallpaper_size_scale_or_radius_change() {
        let mut desktop = DesktopState::new(64, 64);
        let wp1 = solid_wallpaper(64, 64, 0xffd0_d8e8);
        desktop.set_layers(vec![wp1.clone()]);
        assert_eq!(desktop.glass_cache_rebuilds(), 1);

        // Moving pointer or adding/moving panel/app does NOT rebuild glass cache.
        let mut layers = vec![
            wp1.clone(),
            SurfaceLayer {
                client_id: 2,
                surface_id: 1,
                x: 8,
                y: 8,
                width: 32,
                height: 24,
                pixels: vec![0x80ff_ffff; 32 * 24].into(),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
            },
        ];
        desktop.set_layers(layers.clone());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);

        layers[1].x = 16;
        desktop.set_layers(layers.clone());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);

        // Changing blur radius, scale, output size, or wallpaper buffer DOES rebuild.
        desktop.set_blur_radius(16);
        assert_eq!(desktop.glass_cache_rebuilds(), 2);

        desktop.set_output_geometry(64, 64, 2);
        assert_eq!(desktop.glass_cache_rebuilds(), 3);

        desktop.set_output_geometry(80, 64, 2);
        assert_eq!(desktop.glass_cache_rebuilds(), 4);

        layers[0] = solid_wallpaper(80, 64, 0xff10_1218);
        desktop.set_layers(layers);
        assert_eq!(desktop.glass_cache_rebuilds(), 5);
    }

    #[test]
    fn adaptive_luma_flips_bright_and_dim_with_hysteresis_and_per_surface_regions() {
        let mut desktop = DesktopState::new(100, 100);
        // Split wallpaper: top half bright (0xfff0f0f0), bottom half dark (0xff101010).
        let mut wp_pixels = vec![0xfff0_f0f0; 100 * 50];
        wp_pixels.extend(vec![0xff10_1010; 100 * 50]);
        let top_panel = SurfaceLayer {
            client_id: 1,
            surface_id: 10,
            x: 0,
            y: 0,
            width: 100,
            height: 20,
            pixels: vec![0x60ffffff; 100 * 20].into(),
            kind: LayerKind::Panel,
            argb: true,
            decoration: None,
            glass_regions: Arc::from([]),
        };
        let bottom_panel = SurfaceLayer {
            client_id: 1,
            surface_id: 11,
            x: 0,
            y: 80,
            width: 100,
            height: 20,
            pixels: vec![0x60000000; 100 * 20].into(),
            kind: LayerKind::Panel,
            argb: true,
            decoration: None,
            glass_regions: Arc::from([]),
        };
        desktop.set_layers(vec![
            SurfaceLayer {
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 100,
                height: 100,
                pixels: wp_pixels.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
            },
            top_panel,
            bottom_panel,
        ]);
        let wires = desktop.surface_theme_wires();
        let top_tokens = wires[&(1, 10)].to_tokens().unwrap();
        let bottom_tokens = wires[&(1, 11)].to_tokens().unwrap();
        assert_eq!(top_tokens.side, Side::Bright);
        assert_eq!(bottom_tokens.side, Side::Dim);

        // Hysteresis on overall luminance: Bright stays Bright at L=0.47, flips at L=0.40.
        let mut h = DesktopState::new(32, 32);
        h.set_layers(vec![solid_wallpaper(32, 32, 0xffe0_e0e0)]);
        assert_eq!(h.tokens().side, Side::Bright);
        // sRGB grey 0x80 = 0.502 -> inside band, stays Bright; 0x79 (~0.474) -> stays Bright.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xff79_7979)]);
        assert_eq!(h.tokens().side, Side::Bright);
        // 0x66 (~0.40) -> < 0.45 -> flips to Dim.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xff66_6666)]);
        assert_eq!(h.tokens().side, Side::Dim);
        // 0x85 (~0.52) -> <= 0.55 -> stays Dim.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xff85_8585)]);
        assert_eq!(h.tokens().side, Side::Dim);
        // 0xa0 (~0.627) -> > 0.55 -> flips back to Bright.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xffa0_a0a0)]);
        assert_eq!(h.tokens().side, Side::Bright);
    }

    #[test]
    fn glass_regions_use_cache_over_wallpaper_and_live_blur_over_windows() {
        let mut desktop = DesktopState::new(128, 128);
        let wp = (0..128 * 128u32)
            .map(|i| 0xff00_0000 | ((i % 255) << 16) | (((i * 3) % 255) << 8) | ((i * 7) % 255))
            .collect::<Vec<_>>();
        let region_panel = vec![0x40ff_ffff; 64 * 48];
        let regions = Arc::from([GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 48,
            },
            radius: 10,
            kind: GlassKind::Panel,
        }]);
        // Only wallpaper underneath -> uses GlassCache, zero BlurCache hits.
        desktop.set_layers(vec![
            SurfaceLayer {
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 128,
                pixels: wp.clone().into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
            },
            SurfaceLayer {
                client_id: 2,
                surface_id: 2,
                x: 32,
                y: 64,
                width: 64,
                height: 48,
                pixels: region_panel.clone().into(),
                kind: LayerKind::Overlay,
                argb: true,
                decoration: None,
                glass_regions: Arc::clone(&regions),
            },
        ]);
        let mut backend = HeadlessBackend::new(128, 128).unwrap();
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        assert!(desktop.glass_cache_hits() >= 1);
        assert_eq!(desktop.blur_cache_hits(), 0);

        // Place an application window underneath the overlay -> falls back to live ¼-scale blur.
        desktop.set_layers(vec![
            SurfaceLayer {
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 128,
                pixels: wp.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
            },
            SurfaceLayer {
                client_id: 3,
                surface_id: 3,
                x: 16,
                y: 50,
                width: 96,
                height: 60,
                pixels: vec![0xffd0_4020; 96 * 60].into(),
                kind: LayerKind::Application,
                argb: false,
                decoration: Some(DecorationMetadata::default()),
                glass_regions: Arc::from([]),
            },
            SurfaceLayer {
                client_id: 2,
                surface_id: 2,
                x: 32,
                y: 64,
                width: 64,
                height: 48,
                pixels: region_panel.into(),
                kind: LayerKind::Overlay,
                argb: true,
                decoration: None,
                glass_regions: regions,
            },
        ]);
        assert!(desktop.render(&mut backend).unwrap());
        desktop.handle_input(InputEvent::PointerMotion { x: 40.0, y: 72.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert!(desktop.blur_cache_hits() >= 1);
    }
}
