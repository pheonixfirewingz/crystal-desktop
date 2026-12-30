//! Displays beyond the primary: where they sit, what each one shows, and
//! drawing them. The primary keeps the session's own [`DesktopState`]; each
//! other head gets one of its own, fed the surfaces it shows, moved into its
//! coordinates and drawn at its scale.

use super::{layer, report_shown, to_phys_rect};
use crate::options::Options;
use crystal_comp::desktop::{Backend, DesktopState, InputEvent, SurfaceLayer};
use crystal_comp::inner::{InnerServer, SurfaceKind, SurfaceSnapshot};
use crystal_comp::outputs::{HeadInfo, Layout, PlacedHead, Placement};
use crystal_renderer::Rect;
use crystal_renderer::color::ColorFilter;
use std::collections::HashMap;
use std::sync::Arc;

/// A wallpaper read back from the GPU: its surface, commit, and pixels.
type HeldWallpaper = ((u64, u32), u64, Arc<[u32]>);

/// A display beyond the primary.
pub(super) struct ExtraHead {
    pub desktop: DesktopState,
    /// The pointer position last given to `desktop`, in its pixels.
    pointer: (f64, f64),
}

#[derive(Default)]
pub(super) struct Heads {
    pub layout: Layout,
    /// `layout.heads[1..]`, in order.
    pub extra: Vec<ExtraHead>,
    /// The layout must be worked out again: the displays, the primary's
    /// scale, or the config changed.
    pub dirty: bool,
    /// The wallpaper's pixels, read back from the primary's GPU after it
    /// let the CPU copy go, for heads connected later. Dropped with the
    /// last extra head.
    wallpaper: Option<HeldWallpaper>,
    /// The head whose flip reports the last drawn frame's presentation.
    pub shown_head: usize,
    /// A kiosk program runs: only the primary shows anything.
    kiosk: bool,
}

/// The scale of a head beyond the primary: `display_scale:<connector>`
/// from the config, else the size's default on a real display.
fn extra_scale_120(options: &Options, config: &crystal_config::Config, info: &HeadInfo) -> u32 {
    if options.deterministic {
        return options.scale_120.unwrap_or(120);
    }
    if let Some(choice) = config.display_preference("display_scale", &info.name, false)
        && let Some(scale) = crystal_config::display_scale_120(choice)
    {
        return scale;
    }
    if options.backend == "drm" {
        return crystal_config::default_scale_120_for_resolution(info.size.0, info.size.1);
    }
    options.scale_120.unwrap_or(120)
}

/// `display_position:<connector>` from the config: the logical top-left
/// corner as `x,y`.
fn configured_position(config: &crystal_config::Config, name: &str) -> Option<(i32, i32)> {
    let value = config
        .preferences
        .get(&format!("display_position:{name}"))?;
    let (x, y) = value.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// Settings every head's desktop shares with the primary's.
pub(super) fn configure_head(
    desktop: &mut DesktopState,
    config: &crystal_config::Config,
    options: &Options,
) {
    desktop.set_blur_radius(config.effective_blur_radius());
    desktop.set_accent(config.accent_rgb());
    desktop.set_text_scale(crystal_config::text_scale(
        config.preference("text_size", "Default"),
    ));
    if !options.deterministic {
        let size = |choice: &str| crystal_config::pointer_size(choice) as f32;
        desktop
            .set_pointer_scale(size(config.preference("pointer_size", "Normal")) / size("Normal"));
        let preset = crystal_config::WallpaperPreset::parse(
            config.effective_wallpaper(crystal_sys::time::local_time()),
        );
        desktop.set_wallpaper_preset(preset);
    }
    desktop.set_power_saver(config.quick.power_saver && !options.deterministic);
}

impl Heads {
    /// No heads yet; the first [`Self::relayout`] finds them.
    pub fn new() -> Self {
        Self {
            dirty: true,
            ..Self::default()
        }
    }

    /// Lays the backend's heads out again when something changed. Returns
    /// whether the layout did.
    pub fn relayout<B: Backend>(
        &mut self,
        backend: &mut B,
        inner: &InnerServer,
        options: &Options,
        config: &crystal_config::Config,
        primary_scale_120: u32,
    ) -> bool {
        if backend.take_heads_changed() {
            self.dirty = true;
        }
        if !std::mem::take(&mut self.dirty) {
            return false;
        }
        let infos = backend.heads();
        // Positions are relative to the chosen main display; while another
        // stands in for it, that one is the origin.
        let origin = infos
            .first()
            .filter(|primary| {
                config
                    .main_display()
                    .is_some_and(|main| main != primary.name)
            })
            .and_then(|primary| configured_position(config, &primary.name))
            .unwrap_or_default();
        let placements: Vec<Placement> = infos
            .iter()
            .enumerate()
            .map(|(index, info)| {
                if index == 0 {
                    Placement {
                        position: None,
                        scale_120: Some(primary_scale_120),
                    }
                } else {
                    Placement {
                        position: configured_position(config, &info.name)
                            .map(|(x, y)| (x.saturating_sub(origin.0), y.saturating_sub(origin.1))),
                        scale_120: Some(extra_scale_120(options, config, info)),
                    }
                }
            })
            .collect();
        let layout = Layout::arrange(&infos, &placements, |_| primary_scale_120);
        if layout == self.layout {
            return false;
        }
        let extra = layout.heads.len().saturating_sub(1);
        self.extra.truncate(extra);
        while self.extra.len() < extra {
            let head = &layout.heads[self.extra.len() + 1];
            let mut desktop = DesktopState::new(head.info.size.0, head.info.size.1);
            desktop.set_damage_overlay(options.damage_overlay);
            desktop.set_frame_stats(options.frame_stats);
            desktop.set_deterministic_metrics(options.deterministic);
            desktop.set_blur_enabled(!options.no_blur);
            // The kiosk program (the login screen) is on the primary
            // alone; the other displays stay black.
            desktop.set_kiosk_mode(options.kiosk.is_some());
            configure_head(&mut desktop, config, options);
            self.extra.push(ExtraHead {
                desktop,
                pointer: (-1.0, -1.0),
            });
        }
        for (extra, head) in self.extra.iter_mut().zip(&layout.heads[1..]) {
            extra.desktop.set_output_geometry_120(
                head.info.size.0,
                head.info.size.1,
                head.scale_120,
            );
        }
        if self.extra.is_empty() {
            self.wallpaper = None;
        }
        for head in &layout.heads {
            eprintln!(
                "crystal-comp: display {} {}x{} at {}% on ({}, {}) {}x{}",
                head.info.name,
                head.info.size.0,
                head.info.size.1,
                (head.scale_120 * 100 + 60) / 120,
                head.logical.x,
                head.logical.y,
                head.logical.width,
                head.logical.height,
            );
        }
        // A kiosk keeps the pointer and its window on the primary.
        self.kiosk = options.kiosk.is_some();
        if self.kiosk {
            let primary = Layout {
                heads: layout.heads.iter().take(1).cloned().collect(),
            };
            backend.set_head_rects(&primary.desktop_rects());
            inner.set_heads(&primary);
        } else {
            backend.set_head_rects(&layout.desktop_rects());
            inner.set_heads(&layout);
        }
        self.shown_head = 0;
        self.layout = layout;
        true
    }

    pub fn is_single(&self) -> bool {
        self.extra.is_empty()
    }

    /// Every extra head's desktop.
    pub fn desktops(&mut self) -> impl Iterator<Item = &mut DesktopState> {
        self.extra.iter_mut().map(|head| &mut head.desktop)
    }

    /// Keeps the wallpaper's pixels for heads that still need them once the
    /// primary released its CPU copy, reading them back from its GPU.
    fn wallpaper_pixels<B: Backend>(
        &mut self,
        backend: &mut B,
        wallpaper: &SurfaceSnapshot,
    ) -> Option<Arc<[u32]>> {
        let key = (wallpaper.client_id, wallpaper.surface_id);
        let commit = wallpaper.history.commit;
        if !wallpaper.pixels.is_empty() {
            self.wallpaper = None;
            return None;
        }
        if let Some((held, held_commit, pixels)) = &self.wallpaper
            && *held == key
            && *held_commit == commit
        {
            return Some(Arc::clone(pixels));
        }
        let pixels: Arc<[u32]> = backend.read_uploaded_surface(key.0, key.1)?.into();
        self.wallpaper = Some((key, commit, Arc::clone(&pixels)));
        Some(pixels)
    }

    /// Gives every extra head the layers it shows of `surfaces`.
    pub fn set_layers<B: Backend>(&mut self, backend: &mut B, surfaces: &[SurfaceSnapshot]) {
        if self.extra.is_empty() || self.kiosk {
            return;
        }
        let wallpaper = surfaces
            .iter()
            .find(|surface| surface.kind == SurfaceKind::Wallpaper)
            .and_then(|wallpaper| self.wallpaper_pixels(backend, wallpaper));
        for (extra, head) in self.extra.iter_mut().zip(&self.layout.heads[1..]) {
            extra
                .desktop
                .set_layers(head_layers(surfaces, head, wallpaper.as_ref()));
        }
    }

    /// The snap preview, on whichever head shows it.
    pub fn set_snap_preview(&mut self, preview: Option<Rect>) {
        for (extra, head) in self.extra.iter_mut().zip(&self.layout.heads[1..]) {
            extra.desktop.set_snap_preview(preview.and_then(|rect| {
                let inside = Rect {
                    x: rect.x - head.logical.x,
                    y: rect.y - head.logical.y,
                    ..rect
                };
                overlaps(head.logical, rect).then(|| {
                    to_phys_rect(
                        inside.x,
                        inside.y,
                        inside.width,
                        inside.height,
                        head.scale_120,
                    )
                })
            }));
        }
    }

    /// Moves every extra head's pointer to `(x, y)` desktop units.
    pub fn move_pointer(&mut self, (x, y): (f64, f64), primary_scale_120: u32) {
        let to_logical = 120.0 / f64::from(primary_scale_120.max(120));
        let (x, y) = (x * to_logical, y * to_logical);
        for (extra, head) in self.extra.iter_mut().zip(&self.layout.heads[1..]) {
            let position = head.to_physical(x, y);
            if extra.pointer != position {
                extra.pointer = position;
                extra.desktop.handle_input(InputEvent::PointerMotion {
                    x: position.0,
                    y: position.1,
                });
            }
        }
    }

    /// Draws every extra head whose last frame is on screen. Returns the
    /// first head (1-based) that drew, if any.
    pub fn render<B: Backend>(&mut self, backend: &mut B) -> std::io::Result<Option<usize>> {
        let mut drew = None;
        for (index, extra) in self.extra.iter_mut().enumerate() {
            backend.select_head(index + 1);
            let result = extra.desktop.render(backend);
            backend.select_head(0);
            if result? && drew.is_none() {
                drew = Some(index + 1);
            }
        }
        Ok(drew)
    }

    /// Positions every extra head's cursor plane.
    pub fn sync_cursor_planes<B: Backend>(&mut self, backend: &mut B) {
        for (index, extra) in self.extra.iter_mut().enumerate() {
            backend.select_head(index + 1);
            extra.desktop.sync_cursor_plane(backend);
        }
        backend.select_head(0);
    }

    /// Whether any extra head still has damage waiting for its next frame.
    pub fn has_pending_damage(&self) -> bool {
        self.extra
            .iter()
            .any(|extra| extra.desktop.has_pending_damage())
    }

    /// Whether any extra head currently shows `surface`.
    pub fn shows_surface(&self, surface: (u64, u32)) -> bool {
        self.extra
            .iter()
            .any(|extra| extra.desktop.shows_surface(surface))
    }

    /// Whether any head's last frame is still on its way to the screen.
    pub fn any_pending<B: Backend>(&self, backend: &mut B) -> bool {
        if backend.frame_pending() {
            return true;
        }
        let pending = (1..=self.extra.len()).any(|head| {
            backend.select_head(head);
            backend.frame_pending()
        });
        backend.select_head(0);
        pending
    }

    /// Reports the last drawn frame's presentation from the head that drew
    /// it.
    pub fn report_shown<B: Backend>(
        &self,
        backend: &mut B,
        inner: &InnerServer,
        awaiting: &mut Option<u64>,
    ) {
        backend.select_head(self.shown_head);
        report_shown(backend, inner, awaiting);
        // Flips of other heads are not reported; take them so they do not
        // stand in for a later frame.
        if self.shown_head != 0 {
            backend.select_head(0);
            let _ = backend.take_shown_frame();
        }
        for head in (1..=self.extra.len()).filter(|&head| head != self.shown_head) {
            backend.select_head(head);
            let _ = backend.take_shown_frame();
        }
        backend.select_head(0);
    }

    /// Per-surface themes of every head: the primary's, with those of
    /// surfaces only the other heads show.
    pub fn surface_themes(
        &self,
        primary: &DesktopState,
    ) -> Option<HashMap<(u64, u32), crystal_renderer::ThemeWire>> {
        if self.extra.is_empty() {
            return None;
        }
        let mut themes = primary.surface_theme_wires().clone();
        for extra in &self.extra {
            for (key, wire) in extra.desktop.surface_theme_wires() {
                themes.entry(*key).or_insert(*wire);
            }
        }
        Some(themes)
    }

    /// Applies `filter` on every extra head.
    pub fn set_color_filter(&mut self, filter: ColorFilter) {
        for desktop in self.desktops() {
            desktop.set_color_filter(filter);
        }
    }
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width as i32
        && b.x < a.x + a.width as i32
        && a.y < b.y + b.height as i32
        && b.y < a.y + a.height as i32
}

fn snapshot_rect(surface: &SurfaceSnapshot) -> Rect {
    Rect {
        x: surface.x,
        y: surface.y,
        width: surface.width,
        height: surface.height,
    }
}

/// Whether the primary shows `surface` when other heads exist: the
/// wallpaper, and every surface on it (windows and the shell's own
/// surfaces, which it places on the display they belong to).
pub(super) fn primary_shows(surface: &SurfaceSnapshot, primary: &PlacedHead) -> bool {
    surface.kind == SurfaceKind::Wallpaper || overlaps(primary.logical, snapshot_rect(surface))
}

/// The layers head `head` shows: the wallpaper stretched over it, and
/// every surface on it (windows, popups, the shell's taskbar and panels),
/// in its own coordinates.
pub(super) fn head_layers(
    surfaces: &[SurfaceSnapshot],
    head: &PlacedHead,
    wallpaper_pixels: Option<&Arc<[u32]>>,
) -> Vec<SurfaceLayer> {
    surfaces
        .iter()
        .filter_map(|surface| {
            let mut surface = match surface.kind {
                SurfaceKind::Wallpaper => {
                    let mut wallpaper = surface.clone();
                    wallpaper.x = head.logical.x;
                    wallpaper.y = head.logical.y;
                    wallpaper.width = head.logical.width;
                    wallpaper.height = head.logical.height;
                    if wallpaper.pixels.is_empty()
                        && let Some(pixels) = wallpaper_pixels
                    {
                        wallpaper.pixels = Arc::clone(pixels);
                    }
                    wallpaper
                }
                _ if overlaps(head.logical, snapshot_rect(surface)) => surface.clone(),
                _ => return None,
            };
            surface.x -= head.logical.x;
            surface.y -= head.logical.y;
            Some(layer(surface, head.scale_120))
        })
        .collect()
}
