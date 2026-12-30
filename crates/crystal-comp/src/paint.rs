//! The drawing interface the compositor core composes through.
//!
//! The core describes a frame as painter calls and never learns which
//! renderer runs them. [`Painter::Software`] forwards every call to the
//! software [`Canvas`] unchanged, so software frames (and the goldens) are
//! exactly what they were before painters existed. [`Painter::Gpu`] records
//! the same calls as Vulkan draws (`crate::gpu`). Small content that is only
//! drawn by the software renderer (title bars, icons, text) goes through
//! [`Painter::patch`]: drawn into a transparent CPU buffer once, cached, and
//! composited over, which equals drawing it in place because premultiplied
//! source-over is associative.

use crate::desktop::SurfaceLayer;
use crate::gpu::GpuPainter;
use crate::view::ScreenView;
use crystal_renderer::{
    BlurCache, Canvas, CornerRadii, GlassCache, GlassColors, GlassMask, Rect, SoftwareFont,
};
use std::sync::Arc;

/// The missing-content checkerboard's light squares.
pub const MISSING_PURPLE: u32 = 0xff9b_30ff;

/// Where a glass backdrop shows.
#[derive(Clone, Copy)]
pub enum Mask<'a> {
    /// A rounded rectangle with per-corner radii.
    Corners(CornerRadii),
    /// A rounded rectangle: top corners, then bottom corners.
    Rounded { top: u32, bottom: u32 },
    /// The surface's own alpha (shell panels draw their glass shape).
    Surface(&'a SurfaceLayer),
}

impl<'a> Mask<'a> {
    fn software(self) -> GlassMask<'a> {
        match self {
            Self::Corners(radii) => GlassMask::Corners(radii),
            Self::Rounded { top, bottom } => GlassMask::Rounded { top, bottom },
            Self::Surface(layer) => GlassMask::Alpha(&layer.pixels),
        }
    }
}

/// A renderer for one frame. Every operation is limited to the clip.
#[expect(
    clippy::large_enum_variant,
    reason = "one per frame on the stack; boxing the canvas would allocate every frame"
)]
pub enum Painter<'a> {
    Software(Canvas<'a>),
    Gpu(&'a mut GpuPainter),
}

impl Painter<'_> {
    /// Starts a frame over `damage`. Returns the damage to compose when the
    /// renderer needs more than `damage` (a GPU target that missed frames),
    /// `None` when `damage` is enough.
    pub fn prepare(
        &mut self,
        damage: &[Rect],
        layers: &[SurfaceLayer],
        glass: &GlassCache,
        extra_dmabufs: &[(Rect, &crate::phone::CardDmabuf)],
    ) -> std::io::Result<Option<Vec<Rect>>> {
        match self {
            Self::Software(_) => Ok(None),
            Self::Gpu(gpu) => gpu
                .prepare(damage.to_vec(), layers, glass, extra_dmabufs)
                .map(Some),
        }
    }

    /// What the screen shows of the frame. The software canvas always shows
    /// it as composed; the core draws the view from it.
    pub fn set_view(&mut self, view: ScreenView) -> std::io::Result<()> {
        match self {
            Self::Software(_) => Ok(()),
            Self::Gpu(gpu) => gpu.set_view(view),
        }
    }

    /// The software canvas: its live glass can be updated in part (see
    /// `BlurCache::live_area`).
    pub fn is_software(&self) -> bool {
        matches!(self, Self::Software(_))
    }

    pub fn set_clip(&mut self, rect: Rect) {
        match self {
            Self::Software(canvas) => canvas.set_clip(rect),
            Self::Gpu(gpu) => gpu.set_clip(rect),
        }
    }

    pub fn clip(&self) -> Rect {
        match self {
            Self::Software(canvas) => canvas.clip(),
            Self::Gpu(gpu) => gpu.clip(),
        }
    }

    /// Replaces the pixels of `rect` with `color`.
    pub fn fill(&mut self, rect: Rect, color: u32) {
        match self {
            Self::Software(canvas) => canvas.fill(rect, color),
            Self::Gpu(gpu) => gpu.fill(rect, color),
        }
    }

    /// A black and purple checkerboard over `rect`: content that should be
    /// there is missing (no wallpaper, a buffer the renderer could not
    /// read), shown so it cannot pass for a dark screen.
    pub fn missing(&mut self, rect: Rect) {
        const SQUARE: i32 = 32;
        self.fill(rect, MISSING_PURPLE);
        let Some(area) = rect.intersect(self.clip()) else {
            return;
        };
        let first_x = area.x.div_euclid(SQUARE) * SQUARE;
        let first_y = area.y.div_euclid(SQUARE) * SQUARE;
        let (right, bottom) = (area.x + area.width as i32, area.y + area.height as i32);
        for y in (first_y..bottom).step_by(SQUARE as usize) {
            for x in (first_x..right).step_by(SQUARE as usize) {
                if (x / SQUARE + y / SQUARE) % 2 == 0 {
                    let square = Rect {
                        x,
                        y,
                        width: SQUARE as u32,
                        height: SQUARE as u32,
                    };
                    if let Some(square) = square.intersect(area) {
                        self.fill(square, 0xff00_0000);
                    }
                }
            }
        }
    }

    /// Composites `color` over `rect`.
    pub fn blend(&mut self, rect: Rect, color: u32) {
        match self {
            Self::Software(canvas) => canvas.blend(rect, color),
            Self::Gpu(gpu) => gpu.rounded(rect, CornerRadii::uniform(0.0), color, None),
        }
    }

    pub fn shadow(&mut self, rect: Rect, radius: u32, blur: u32, offset: (i32, i32), color: u32) {
        match self {
            Self::Software(canvas) => canvas.shadow(rect, radius, blur, offset, color),
            Self::Gpu(gpu) => gpu.shadow(rect, radius, blur, offset, color),
        }
    }

    pub fn rounded_fill(&mut self, rect: Rect, radius: u32, color: u32) {
        match self {
            Self::Software(canvas) => canvas.rounded_fill(rect, radius, color),
            Self::Gpu(gpu) => gpu.rounded(rect, CornerRadii::uniform(radius as f32), color, None),
        }
    }

    pub fn rounded_fill_corners(&mut self, rect: Rect, radii: CornerRadii, color: u32) {
        match self {
            Self::Software(canvas) => canvas.rounded_fill_corners(rect, radii, color),
            Self::Gpu(gpu) => gpu.rounded(rect, radii, color, None),
        }
    }

    pub fn rounded_border(&mut self, rect: Rect, radius: u32, thickness: u32, color: u32) {
        match self {
            Self::Software(canvas) => canvas.rounded_border(rect, radius, thickness, color),
            Self::Gpu(gpu) => {
                if thickness > 0 {
                    gpu.rounded(
                        rect,
                        CornerRadii::uniform(radius as f32),
                        color,
                        Some(thickness as f32),
                    );
                }
            }
        }
    }

    pub fn rounded_border_corners(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        thickness: f32,
        color: u32,
    ) {
        match self {
            Self::Software(canvas) => canvas.rounded_border_corners(rect, radii, thickness, color),
            Self::Gpu(gpu) => {
                if thickness > 0.0 {
                    gpu.rounded(rect, radii, color, Some(thickness));
                }
            }
        }
    }

    /// Sets the adaptive side for per-pixel glass backdrop contrast clamping.
    pub fn set_glass_side(&mut self, side: Option<crystal_renderer::Side>) {
        match self {
            Self::Software(canvas) => canvas.set_glass_side(side),
            Self::Gpu(gpu) => gpu.set_glass_side(side),
        }
    }

    /// The cached, blurred wallpaper inside `mask`.
    pub fn glass_from_cache(&mut self, rect: Rect, mask: Mask<'_>, cache: &mut GlassCache) {
        match self {
            Self::Software(canvas) => {
                canvas.glass_backdrop_from_cache(rect, mask.software(), cache);
            }
            Self::Gpu(gpu) => gpu.glass_from_cache(rect, mask),
        }
    }

    /// A live blur of whatever is already drawn under `rect`, inside
    /// `mask`. Reads the whole region, so the clip must cover it.
    pub fn glass_live(&mut self, rect: Rect, radius: u32, mask: Mask<'_>, cache: &mut BlurCache) {
        match self {
            Self::Software(canvas) => canvas.glass_backdrop(rect, radius, mask.software(), cache),
            Self::Gpu(gpu) => gpu.glass_live(rect, radius, mask),
        }
    }

    /// A window's content: `buffer` pixels of its buffer fill the layer's
    /// rectangle from the top left, `fallback` the rest; the bottom corners
    /// are rounded by `radius`. When `layer.scale_buffer` is set and the
    /// buffer size differs from the physical layer rectangle, the buffer is
    /// bilinearly scaled to fill the layer rectangle.
    pub fn window(&mut self, layer: &SurfaceLayer, buffer: (u32, u32), radius: u32, fallback: u32) {
        self.window_at(layer, (0, 0), buffer, radius, fallback);
    }

    /// Like [`Self::window`], shifted by `offset` pixels (used for jelly-window
    /// horizontal strip rendering).
    pub fn window_at(
        &mut self,
        layer: &SurfaceLayer,
        offset: (i32, i32),
        buffer: (u32, u32),
        radius: u32,
        fallback: u32,
    ) {
        let x = layer.x + offset.0;
        let y = layer.y + offset.1;
        match self {
            Self::Software(canvas) => {
                canvas.set_opacity(layer.opacity_u8());
                if layer.scale_buffer && buffer != (layer.width, layer.height) {
                    canvas.blit_scaled(
                        x,
                        y,
                        layer.width,
                        layer.height,
                        buffer.0,
                        buffer.1,
                        &layer.pixels,
                        layer.argb,
                        radius,
                        crystal_renderer::RoundCorners::Bottom,
                        None,
                    );
                } else {
                    canvas.blit_window_buffer(
                        x,
                        y,
                        layer.width,
                        layer.height,
                        buffer.0,
                        buffer.1,
                        &layer.pixels,
                        layer.argb,
                        radius,
                        fallback,
                    );
                }
                canvas.set_opacity(255);
            }
            Self::Gpu(gpu) => gpu.window_at(layer, offset, buffer, radius, fallback),
        }
    }

    /// A surface drawn as is (panels, popups, the wallpaper), or bilinearly
    /// scaled when `layer.scale_buffer` is set and the buffer differs from the
    /// physical layer size.
    pub fn surface(&mut self, layer: &SurfaceLayer) {
        let buffer = layer.buffer_dimensions();
        match self {
            Self::Software(canvas) => {
                canvas.set_opacity(layer.opacity_u8());
                if layer.scale_buffer && buffer != (layer.width, layer.height) {
                    canvas.blit_scaled(
                        layer.x,
                        layer.y,
                        layer.width,
                        layer.height,
                        buffer.0,
                        buffer.1,
                        &layer.pixels,
                        layer.argb,
                        0,
                        crystal_renderer::RoundCorners::All,
                        None,
                    );
                } else if layer.argb {
                    canvas.blit_argb(layer.x, layer.y, layer.width, layer.height, &layer.pixels);
                } else {
                    canvas.blit_xrgb(layer.x, layer.y, layer.width, layer.height, &layer.pixels);
                }
                canvas.set_opacity(255);
            }
            Self::Gpu(gpu) => gpu.window(layer, buffer, 0, 0),
        }
    }

    /// Draws the wallpaper layer, evaluating built-in procedural presets directly
    /// into the damaged clip (on GPU with HDR precision, or on demand on the
    /// software canvas) and falling back to [`Self::surface`].
    pub fn wallpaper(
        &mut self,
        layer: &SurfaceLayer,
        preset: Option<crystal_config::WallpaperPreset>,
    ) {
        match self {
            Self::Software(canvas) => {
                if layer.opacity_u8() == 255
                    && let Some(procedural) = preset.and_then(procedural_preset)
                {
                    canvas.procedural_wallpaper(
                        procedural,
                        Rect {
                            x: layer.x,
                            y: layer.y,
                            width: layer.width,
                            height: layer.height,
                        },
                    );
                } else {
                    self.surface(layer);
                }
            }
            Self::Gpu(gpu) => gpu.wallpaper(layer, preset),
        }
    }

    /// `pixels` (`size`) scaled into `rect` with all corners rounded.
    pub fn scaled(
        &mut self,
        rect: Rect,
        size: (u32, u32),
        pixels: &Arc<[u32]>,
        argb: bool,
        radius: u32,
        backdrop: Option<u32>,
    ) {
        match self {
            Self::Software(canvas) => canvas.blit_scaled(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                size.0,
                size.1,
                pixels,
                argb,
                radius,
                crystal_renderer::RoundCorners::All,
                backdrop,
            ),
            Self::Gpu(gpu) => gpu.scaled(rect, size, pixels, argb, radius, backdrop),
        }
    }

    /// Samples a client dma-buf directly into `rect` with all corners rounded.
    /// Returns `false` on the software renderer or if the buffer was not
    /// imported so the caller can draw a fallback.
    pub fn scaled_dmabuf(
        &mut self,
        rect: Rect,
        card: &crate::phone::CardDmabuf,
        radius: u32,
        backdrop: Option<u32>,
    ) -> bool {
        match self {
            Self::Software(_) => false,
            Self::Gpu(gpu) => gpu.scaled_dmabuf(rect, card, radius, backdrop),
        }
    }

    /// The glass material's tint, rim, and optional shadow.
    pub fn glass_tint(&mut self, rect: Rect, radii: CornerRadii, colors: GlassColors) {
        match self {
            Self::Software(canvas) => canvas.glass_tint(rect, radii, colors),
            Self::Gpu(_) => {
                // Hashed field by field: no string per call, every frame.
                let radii_bits = [
                    radii.top_left,
                    radii.top_right,
                    radii.bottom_right,
                    radii.bottom_left,
                ]
                .map(f32::to_bits);
                let key = hash(&(
                    rect.width,
                    rect.height,
                    radii_bits,
                    [
                        colors.glass_hi,
                        colors.glass,
                        colors.rim,
                        colors.edge,
                        colors.shade,
                    ],
                    colors.shadow,
                ));
                // The tint's floating shadow reaches past the rect.
                let margin = if colors.shadow.is_some() { 48 } else { 0 };
                let area = Rect {
                    x: rect.x - margin,
                    y: rect.y - margin,
                    width: rect.width + 2 * margin as u32,
                    height: rect.height + 2 * margin as u32,
                };
                self.patch(area, key, &mut |canvas, dx, dy| {
                    canvas.glass_tint(
                        Rect {
                            x: rect.x + dx,
                            y: rect.y + dy,
                            ..rect
                        },
                        radii,
                        colors,
                    );
                });
            }
        }
    }

    /// Content drawn by the software renderer inside `rect`. `draw`
    /// receives a canvas and the offset to add to screen coordinates; it
    /// must draw the same thing for the same `key` (the GPU caches it).
    pub fn patch(&mut self, rect: Rect, key: u64, draw: &mut dyn FnMut(&mut Canvas<'_>, i32, i32)) {
        match self {
            Self::Software(canvas) => {
                let previous = canvas.clip();
                if let Some(limited) = previous.intersect(rect) {
                    canvas.set_clip(limited);
                    draw(canvas, 0, 0);
                    canvas.set_clip(previous);
                }
            }
            Self::Gpu(gpu) => gpu.patch(rect, key, draw),
        }
    }

    /// One line of UI text with its top-left corner at `(x, top)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "independent drawing inputs; a struct would be built only to be taken apart"
    )]
    pub fn text(
        &mut self,
        font: &mut SoftwareFont,
        clip: Rect,
        x: i32,
        top: i32,
        text: &str,
        color: u32,
        size: u16,
    ) {
        match self {
            Self::Software(canvas) => {
                let (width, height) = canvas.size();
                font.draw_clipped(
                    canvas.pixels_mut(),
                    width,
                    height,
                    clip,
                    x,
                    top,
                    text,
                    color,
                    size,
                );
            }
            Self::Gpu(gpu) => {
                let width = (font.measure(text, size).max(0) as u32) + u32::from(size);
                let height = u32::from(size) * 2;
                let area = Rect {
                    x,
                    y: top,
                    width,
                    height,
                };
                let Some(visible) = clip.intersect(area) else {
                    return;
                };
                let key = hash(&(text, color, size, width));
                let previous = gpu.clip();
                gpu.set_clip(previous.intersect(visible).unwrap_or(Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                }));
                gpu.patch(area, key, &mut |canvas, dx, dy| {
                    let (width, height) = canvas.size();
                    let full = Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    };
                    font.draw_clipped(
                        canvas.pixels_mut(),
                        width,
                        height,
                        full,
                        x + dx,
                        top + dy,
                        text,
                        color,
                        size,
                    );
                });
                gpu.set_clip(previous);
            }
        }
    }
}

/// Maps a built-in [`crystal_config::WallpaperPreset`] to a
/// [`crystal_renderer::ProceduralWallpaper`] when it can be evaluated directly
/// without a pixel buffer.
pub(crate) fn procedural_preset(
    preset: crystal_config::WallpaperPreset,
) -> Option<crystal_renderer::ProceduralWallpaper> {
    use crystal_config::WallpaperPreset;
    use crystal_renderer::ProceduralWallpaper;
    match preset {
        WallpaperPreset::Aurora => Some(ProceduralWallpaper::Aurora),
        WallpaperPreset::Midnight => Some(ProceduralWallpaper::Midnight),
        WallpaperPreset::Dusk => Some(ProceduralWallpaper::Dusk),
        WallpaperPreset::Ember => Some(ProceduralWallpaper::Ember),
        WallpaperPreset::Snow => Some(ProceduralWallpaper::Snow),
        WallpaperPreset::Nebula => None,
    }
}

/// A 64-bit key for patch caching.
pub fn hash(value: &impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(value)
}
