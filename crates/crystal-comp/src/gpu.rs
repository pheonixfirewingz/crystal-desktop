//! Vulkan composition: runs the core's [`Painter`](crate::paint::Painter)
//! calls on the GPU.
//!
//! - Client surfaces live in one texture each, updated from the surface's
//!   damage history, so a terminal line uploads one line.
//! - Client dma-bufs (`zwp_linux_dmabuf_v1`) are sampled where they are:
//!   imported once per buffer, kept while the client keeps the buffer, and
//!   waited on through the buffer's implicit fence, so the CPU never
//!   blocks on a client's rendering.
//! - The wallpaper glass cache (blurred once on the CPU when the wallpaper
//!   changes) is one small texture; cached glass is a single draw.
//! - Live blur copies nothing to the CPU: the region is box-filtered down to
//!   ¼ size on the GPU, blurred with three box-pass pairs, and sampled back.
//! - Title bars, icons, and text are drawn by the software renderer into
//!   small cached patch textures.
//! - The frame renders straight into a scan-out image, repainting only this
//!   frame's damage plus what the image missed since it was last shown.
//!
//! Every cache is bounded and evicted by age.

use crate::desktop::{ClientBuffer, DamageHistory, SurfaceLayer};
use crate::paint::Mask;
use crystal_renderer::{Canvas, CornerRadii, GlassCache, Rect};
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::gpu::{Blend, Device, Dmabuf, Format, Frame, Image, Pipeline};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;

const QUAD: &[u8] = include_bytes!("../shaders/quad.vert.spv");
const SOLID: &[u8] = include_bytes!("../shaders/solid.frag.spv");
const TEXTURE: &[u8] = include_bytes!("../shaders/texture.frag.spv");
const GLASS: &[u8] = include_bytes!("../shaders/glass.frag.spv");
const DOWNSAMPLE: &[u8] = include_bytes!("../shaders/downsample.frag.spv");
const BLUR: &[u8] = include_bytes!("../shaders/blur.frag.spv");

/// Patches kept at most, by count and bytes; the least recently used go.
const MAX_PATCHES: usize = 192;
const MAX_PATCH_BYTES: usize = 16 << 20;
/// Frames an unused cached texture survives.
const CACHE_FRAMES: u64 = 240;
/// Glass saturation from the spec (the cache is saturated on the CPU).
const SATURATION: f32 = 1.7;

fn words(spirv: &[u8]) -> Vec<u32> {
    spirv
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
        .collect()
}

struct Pipelines {
    fill: Pipeline,
    solid: Pipeline,
    texture: Pipeline,
    glass: Pipeline,
    downsample: Pipeline,
    blur: Pipeline,
}

impl Pipelines {
    fn new(device: &Device) -> io::Result<Self> {
        let quad = words(QUAD);
        let pipeline =
            |fragment: &[u8], blend| device.create_pipeline(&quad, &words(fragment), blend);
        Ok(Self {
            fill: pipeline(SOLID, Blend::Replace)?,
            solid: pipeline(SOLID, Blend::Over)?,
            texture: pipeline(TEXTURE, Blend::Over)?,
            glass: pipeline(GLASS, Blend::Over)?,
            downsample: pipeline(DOWNSAMPLE, Blend::Replace)?,
            blur: pipeline(BLUR, Blend::Replace)?,
        })
    }
}

/// The push constants every shader reads (see `shaders/common.glsl`).
#[derive(Clone, Copy, Default)]
struct Push {
    rect: [f32; 4],
    viewport: [f32; 4],
    color: [f32; 4],
    radii: [f32; 4],
    shape: [f32; 4],
    params: [f32; 4],
    extra: [f32; 4],
    extra2: [f32; 4],
}

impl Push {
    fn bytes(&self) -> Vec<u8> {
        [
            self.rect,
            self.viewport,
            self.color,
            self.radii,
            self.shape,
            self.params,
            self.extra,
            self.extra2,
        ]
        .iter()
        .flatten()
        .flat_map(|value| value.to_le_bytes())
        .collect()
    }
}

fn rect4(rect: Rect) -> [f32; 4] {
    [
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    ]
}

/// Premultiplied ARGB to the shaders' RGBA floats.
fn color4(argb: u32) -> [f32; 4] {
    let channel = |shift: u32| ((argb >> shift) & 255) as f32 / 255.0;
    [channel(16), channel(8), channel(0), channel(24)]
}

fn radii4(radii: CornerRadii) -> [f32; 4] {
    [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ]
}

struct SurfaceTexture {
    image: Image,
    history: DamageHistory,
    /// Address of the pixels last uploaded (identity only, never read).
    pixels: usize,
    seen: u64,
}

/// A client dma-buf imported for sampling (`None`: the import failed and
/// the surface shows its fallback colour).
struct Import {
    buffer: Arc<ClientBuffer>,
    image: Option<Image>,
    last_used: u64,
}

/// The dma-buf contents a surface's frame last waited for.
struct ClientFrame {
    buffer: usize,
    history: DamageHistory,
    seen: u64,
}

struct CachedTexture {
    image: Image,
    last_used: u64,
    bytes: usize,
}

/// A render target and whether it has ever been drawn.
struct Target {
    image: Image,
    fresh: bool,
}

/// Two images of one size, for blur ping-pong.
struct BlurPair {
    size: (u32, u32),
    images: [Image; 2],
    last_used: u64,
}

/// The GPU renderer for one output.
pub struct GpuPainter {
    device: Device,
    pipelines: Pipelines,
    size: (u32, u32),
    targets: Vec<Target>,
    current: usize,
    /// Damage of the last frames, newest first, to bring an older target up
    /// to date (buffer age).
    history: VecDeque<Vec<Rect>>,
    frame: Option<Frame>,
    clip: Rect,
    serial: u64,
    surfaces: HashMap<(u64, u32), SurfaceTexture>,
    imports: HashMap<usize, Import>,
    client_frames: HashMap<(u64, u32), ClientFrame>,
    pixel_textures: HashMap<(usize, usize), CachedTexture>,
    patches: HashMap<u64, CachedTexture>,
    glass: Option<(Image, u64)>,
    blur: Vec<BlurPair>,
    scratch: Vec<u32>,
    error: Option<io::Error>,
    /// The (fourcc, modifier) pairs clients may share as dma-bufs.
    client_formats: Vec<(u32, u64)>,
}

impl GpuPainter {
    pub fn new(device: Device, width: u32, height: u32) -> io::Result<Self> {
        let pipelines = Pipelines::new(&device)?;
        let client_formats = Format::ALL
            .into_iter()
            .flat_map(|format| {
                device
                    .texture_modifiers(format)
                    .into_iter()
                    .map(move |modifier| (format.fourcc(), modifier))
            })
            .collect();
        Ok(Self {
            device,
            pipelines,
            size: (width, height),
            targets: Vec::new(),
            current: 0,
            history: VecDeque::new(),
            frame: None,
            clip: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            serial: 0,
            surfaces: HashMap::new(),
            imports: HashMap::new(),
            client_frames: HashMap::new(),
            pixel_textures: HashMap::new(),
            patches: HashMap::new(),
            glass: None,
            blur: Vec::new(),
            scratch: Vec::new(),
            error: None,
            client_formats,
        })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// What clients may share with this renderer: the render node
    /// (`dev_t`) and the (fourcc, modifier) pairs it imports.
    pub fn client_buffer_formats(&self) -> Option<(u64, &[(u32, u64)])> {
        let node = self.device.render_node()?;
        (!self.client_formats.is_empty()).then_some((node, self.client_formats.as_slice()))
    }

    /// Adds a scan-out target with `modifier` and returns its dma-buf for
    /// the display.
    pub fn add_scanout_target(&mut self, format: Format, modifier: u64) -> io::Result<Dmabuf> {
        let (image, dmabuf) =
            self.device
                .create_scanout(self.size.0, self.size.1, format, modifier)?;
        self.targets.push(Target { image, fresh: true });
        Ok(dmabuf)
    }

    /// Adds a target that is only read back (tests, captures).
    pub fn add_offscreen_target(&mut self) -> io::Result<()> {
        let image = self
            .device
            .create_image(self.size.0, self.size.1, Format::Argb8888)?;
        self.targets.push(Target { image, fresh: true });
        Ok(())
    }

    pub fn clear_targets(&mut self) {
        self.targets.clear();
        self.history.clear();
    }

    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    /// Selects the target the next frame renders into.
    pub fn select_target(&mut self, index: usize) {
        self.current = index.min(self.targets.len().saturating_sub(1));
    }

    /// Reads a target back (blocking): for tests and diagnostics.
    pub fn read_target(&self, index: usize) -> io::Result<Vec<u32>> {
        self.device.read_pixels(&self.targets[index].image)
    }

    /// Starts a frame: uploads changed surfaces and the glass cache, and
    /// returns the damage to compose, grown by whatever the selected target
    /// missed while other targets were shown.
    pub fn prepare(
        &mut self,
        damage: Vec<Rect>,
        layers: &[SurfaceLayer],
        glass: &GlassCache,
    ) -> io::Result<Vec<Rect>> {
        if self.targets.is_empty() {
            return Err(io::Error::other("gpu: no render target"));
        }
        self.serial += 1;
        self.error = None;
        let mut frame = self.device.begin_frame()?;
        self.sync_surfaces(&mut frame, layers)?;
        self.sync_glass(&mut frame, glass)?;
        let full = Rect {
            x: 0,
            y: 0,
            width: self.size.0,
            height: self.size.1,
        };
        let target = &mut self.targets[self.current];
        let mut composed = damage.clone();
        if target.fresh {
            composed = vec![full];
            target.fresh = false;
        } else {
            let age = self.targets.len() - 1;
            if self.history.len() < age {
                composed = vec![full];
            } else {
                for older in self.history.iter().take(age) {
                    composed.extend_from_slice(older);
                }
            }
        }
        self.history.push_front(damage);
        self.history.truncate(self.targets.len());
        frame.render(
            &self.targets[self.current].image,
            (0, 0, self.size.0, self.size.1),
            None,
        );
        self.frame = Some(frame);
        self.clip = full;
        Ok(composed)
    }

    /// Submits the frame. The returned sync_file becomes readable when the
    /// GPU has finished (`None`: already finished).
    pub fn finish(&mut self) -> io::Result<Option<OwnedFd>> {
        let frame = self
            .frame
            .take()
            .ok_or_else(|| io::Error::other("gpu: no frame to finish"))?;
        if let Some(error) = self.error.take() {
            drop(frame);
            return Err(error);
        }
        let fence = frame.submit()?;
        self.evict();
        Ok(fence)
    }

    /// Fills every target with black (before the first frame is shown).
    pub fn clear_to_black(&mut self) -> io::Result<()> {
        let mut frame = self.device.begin_frame()?;
        for target in &self.targets {
            frame.render(
                &target.image,
                (0, 0, self.size.0, self.size.1),
                Some([0.0, 0.0, 0.0, 1.0]),
            );
        }
        if let Some(fence) = frame.submit()? {
            let mut fds = [crystal_sys::poll::PollFd::readable(
                crystal_sys::fd::AsFd::as_fd(&fence),
            )];
            crystal_sys::poll::wait(&mut fds, Some(std::time::Duration::from_secs(2)))?;
        }
        Ok(())
    }

    /// Drops the frame being recorded without showing it.
    pub fn abandon(&mut self) {
        self.frame = None;
        for target in &mut self.targets {
            target.fresh = true;
        }
    }

    fn evict(&mut self) {
        let serial = self.serial;
        self.surfaces.retain(|_, surface| surface.seen == serial);
        self.client_frames.retain(|_, frame| frame.seen == serial);
        // An import goes once the client destroyed the buffer (only this
        // cache holds it) or stopped using it.
        self.imports.retain(|_, import| {
            Arc::strong_count(&import.buffer) > 1 && serial - import.last_used < CACHE_FRAMES
        });
        self.pixel_textures
            .retain(|_, cached| serial - cached.last_used < CACHE_FRAMES);
        self.blur
            .retain(|pair| serial - pair.last_used < CACHE_FRAMES);
        self.patches
            .retain(|_, cached| serial - cached.last_used < CACHE_FRAMES);
        let mut bytes: usize = self.patches.values().map(|patch| patch.bytes).sum();
        while self.patches.len() > MAX_PATCHES || bytes > MAX_PATCH_BYTES {
            let Some((&oldest, _)) = self.patches.iter().min_by_key(|(_, patch)| patch.last_used)
            else {
                break;
            };
            if let Some(patch) = self.patches.remove(&oldest) {
                bytes -= patch.bytes;
            }
        }
    }

    fn sync_surfaces(&mut self, frame: &mut Frame, layers: &[SurfaceLayer]) -> io::Result<()> {
        for layer in layers {
            let key = (layer.client_id, layer.surface_id);
            if let Some(buffer) = &layer.dmabuf {
                self.sync_client_buffer(frame, key, buffer, &layer.history)?;
                continue;
            }
            let (width, height) = buffer_size(layer);
            if width == 0 || height == 0 || layer.pixels.len() < width as usize * height as usize {
                continue;
            }
            let address = layer.pixels.as_ptr() as usize;
            let stale = self.surfaces.get(&key).is_none_or(|surface| {
                (surface.image.width(), surface.image.height()) != (width, height)
            });
            if stale {
                let image = self.device.create_image(width, height, Format::Argb8888)?;
                frame.upload(&image, 0, 0, width, height, &layer.pixels, width as usize)?;
                self.surfaces.insert(
                    key,
                    SurfaceTexture {
                        image,
                        history: layer.history.clone(),
                        pixels: address,
                        seen: self.serial,
                    },
                );
                continue;
            }
            let surface = self.surfaces.get_mut(&key).expect("checked above");
            surface.seen = self.serial;
            if surface.pixels == address && surface.history == layer.history {
                continue;
            }
            let full = Rect {
                x: 0,
                y: 0,
                width,
                height,
            };
            let changed = layer.history.since(&surface.history).unwrap_or(full);
            if let Some(rect) = changed.intersect(full) {
                let start = rect.y as usize * width as usize + rect.x as usize;
                frame.upload(
                    &surface.image,
                    rect.x as u32,
                    rect.y as u32,
                    rect.width,
                    rect.height,
                    &layer.pixels[start..],
                    width as usize,
                )?;
            }
            surface.history = layer.history.clone();
            surface.pixels = address;
        }
        Ok(())
    }

    /// Imports a client dma-buf the first time it is seen and makes this
    /// frame wait for the client's rendering whenever new contents arrive.
    fn sync_client_buffer(
        &mut self,
        frame: &mut Frame,
        key: (u64, u32),
        buffer: &Arc<ClientBuffer>,
        history: &DamageHistory,
    ) -> io::Result<()> {
        self.surfaces.remove(&key);
        let address = Arc::as_ptr(buffer) as usize;
        let serial = self.serial;
        let device = &self.device;
        let import = self.imports.entry(address).or_insert_with(|| Import {
            buffer: Arc::clone(buffer),
            image: device
                .import_dmabuf(&buffer.dmabuf.borrow())
                .inspect_err(|error| eprintln!("crystal-comp: client dma-buf import: {error}"))
                .ok(),
            last_used: serial,
        });
        import.last_used = serial;
        if let Some(seen) = self.client_frames.get_mut(&key)
            && seen.buffer == address
            && seen.history == *history
        {
            seen.seen = serial;
            return Ok(());
        }
        // The client's GPU may still be writing: wait for its implicit
        // fence on the GPU (kernels without fence export block in the
        // client's own submission instead).
        if import.image.is_some()
            && let Some(plane) = buffer.dmabuf.planes.first()
            && let Ok(Some(fence)) = crystal_sys::gpu::read_fence(plane.fd.as_fd())
        {
            frame.wait(fence)?;
        }
        self.client_frames.insert(
            key,
            ClientFrame {
                buffer: address,
                history: history.clone(),
                seen: serial,
            },
        );
        Ok(())
    }

    fn sync_glass(&mut self, frame: &mut Frame, glass: &GlassCache) -> io::Result<()> {
        if !glass.is_valid() {
            self.glass = None;
            return Ok(());
        }
        if self
            .glass
            .as_ref()
            .is_some_and(|(_, rebuilds)| *rebuilds == glass.rebuilds())
        {
            return Ok(());
        }
        let (pixels, width, height) = glass.small_pixels();
        let image = self.device.create_image(width, height, Format::Argb8888)?;
        frame.upload(&image, 0, 0, width, height, pixels, width as usize)?;
        self.glass = Some((image, glass.rebuilds()));
        Ok(())
    }

    pub fn set_clip(&mut self, rect: Rect) {
        let full = Rect {
            x: 0,
            y: 0,
            width: self.size.0,
            height: self.size.1,
        };
        self.clip = rect.intersect(full).unwrap_or(Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        });
        if let Some(frame) = self.frame.as_mut() {
            frame.scissor(self.clip.x, self.clip.y, self.clip.width, self.clip.height);
        }
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    fn base(&self, rect: Rect) -> Push {
        Push {
            rect: rect4(rect),
            viewport: [self.size.0 as f32, self.size.1 as f32, 0.0, 0.0],
            shape: rect4(rect),
            ..Push::default()
        }
    }

    fn visible(&self, rect: Rect) -> bool {
        self.frame.is_some() && rect.intersect(self.clip).is_some()
    }

    fn draw(&mut self, pipeline: fn(&Pipelines) -> &Pipeline, textures: &[&Image], push: &Push) {
        if let Some(frame) = self.frame.as_mut() {
            frame.draw(pipeline(&self.pipelines), textures, &push.bytes());
        }
    }

    pub fn fill(&mut self, rect: Rect, color: u32) {
        if !self.visible(rect) {
            return;
        }
        let mut push = self.base(rect);
        push.color = color4(color);
        self.draw(|p| &p.fill, &[], &push);
    }

    /// A rounded rectangle, filled or (with `border`) outlined.
    pub fn rounded(&mut self, rect: Rect, radii: CornerRadii, color: u32, border: Option<f32>) {
        if color == 0 || !self.visible(rect) {
            return;
        }
        let mut push = self.base(rect);
        push.color = color4(color);
        push.radii = radii4(radii);
        push.params = [
            if border.is_some() { 1.0 } else { 0.0 },
            border.unwrap_or(0.0),
            0.0,
            0.0,
        ];
        self.draw(|p| &p.solid, &[], &push);
    }

    pub fn shadow(&mut self, rect: Rect, radius: u32, blur: u32, offset: (i32, i32), color: u32) {
        let blur = blur.clamp(1, 64);
        let shape = Rect {
            x: rect.x + offset.0,
            y: rect.y + offset.1,
            ..rect
        };
        let quad = Rect {
            x: shape.x - blur as i32,
            y: shape.y - blur as i32,
            width: shape.width + 2 * blur,
            height: shape.height + 2 * blur,
        };
        if !self.visible(quad) {
            return;
        }
        let mut push = self.base(quad);
        push.shape = rect4(shape);
        push.color = color4(color);
        push.radii = [radius as f32; 4];
        push.params = [2.0, blur as f32, 0.0, 0.0];
        self.draw(|p| &p.solid, &[], &push);
    }

    pub fn window(
        &mut self,
        layer: &SurfaceLayer,
        buffer_limit: (u32, u32),
        radius: u32,
        fallback: u32,
    ) {
        let rect = Rect {
            x: layer.x,
            y: layer.y,
            width: layer.width,
            height: layer.height,
        };
        if !self.visible(rect) {
            return;
        }
        if let Some(buffer) = &layer.dmabuf {
            let address = Arc::as_ptr(buffer) as usize;
            let image = self
                .imports
                .remove(&address)
                .filter(|import| import.image.is_some());
            let Some(import) = image else {
                crate::paint::Painter::Gpu(self).missing(rect);
                return;
            };
            let image = import.image.as_ref().expect("filtered");
            let offset = layer.source_offset;
            self.draw_window_image(
                rect,
                image,
                layer.argb,
                buffer_limit,
                offset,
                radius,
                fallback,
            );
            self.imports.insert(address, import);
            return;
        }
        let key = (layer.client_id, layer.surface_id);
        let Some(surface) = self.surfaces.remove(&key) else {
            // Never uploaded (a buffer it could not read): make it obvious.
            crate::paint::Painter::Gpu(self).missing(rect);
            return;
        };
        self.draw_window_image(
            rect,
            &surface.image,
            layer.argb,
            buffer_limit,
            (0, 0),
            radius,
            fallback,
        );
        self.surfaces.insert(key, surface);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_window_image(
        &mut self,
        rect: Rect,
        image: &Image,
        argb: bool,
        buffer: (u32, u32),
        offset: (u32, u32),
        radius: u32,
        fallback: u32,
    ) {
        let mut push = self.base(rect);
        let radius = radius.min(rect.width / 2).min(rect.height / 2) as f32;
        let mut flags = if argb { 0 } else { 1 };
        if radius > 0.0 {
            flags |= 8;
        }
        push.radii = [0.0, 0.0, radius, radius];
        push.color = color4(fallback);
        push.params = [flags as f32, 0.0, 0.0, 0.0];
        push.extra = [
            buffer.0.min(image.width().saturating_sub(offset.0)) as f32,
            buffer.1.min(image.height().saturating_sub(offset.1)) as f32,
            offset.0 as f32,
            offset.1 as f32,
        ];
        self.draw(|p| &p.texture, &[image], &push);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn scaled(
        &mut self,
        rect: Rect,
        size: (u32, u32),
        pixels: &Arc<[u32]>,
        argb: bool,
        radius: u32,
        backdrop: Option<u32>,
    ) {
        if !self.visible(rect)
            || size.0 == 0
            || size.1 == 0
            || pixels.len() < size.0 as usize * size.1 as usize
        {
            return;
        }
        let key = (pixels.as_ptr() as usize, pixels.len());
        if !self.pixel_textures.contains_key(&key) {
            let uploaded = self
                .device
                .create_image(size.0, size.1, Format::Argb8888)
                .and_then(|image| {
                    let frame = self.frame.as_mut().expect("visible() checked the frame");
                    frame.upload(&image, 0, 0, size.0, size.1, pixels, size.0 as usize)?;
                    Ok(image)
                });
            match uploaded {
                Ok(image) => {
                    self.pixel_textures.insert(
                        key,
                        CachedTexture {
                            image,
                            last_used: self.serial,
                            bytes: size.0 as usize * size.1 as usize * 4,
                        },
                    );
                }
                Err(error) => {
                    self.error = Some(error);
                    return;
                }
            }
        }
        if let Some(color) = backdrop.filter(|_| argb) {
            self.rounded(rect, CornerRadii::uniform(radius as f32), color, None);
        }
        let Some(cached) = self.pixel_textures.remove(&key) else {
            return;
        };
        let mut push = self.base(rect);
        push.radii = [radius as f32; 4];
        push.params = [(4 | 8 | u32::from(!argb)) as f32, 0.0, 0.0, 0.0];
        push.extra = [size.0 as f32, size.1 as f32, 0.0, 0.0];
        self.draw(|p| &p.texture, &[&cached.image], &push);
        self.pixel_textures.insert(
            key,
            CachedTexture {
                last_used: self.serial,
                ..cached
            },
        );
    }

    fn glass_push(&self, rect: Rect, mask: Mask<'_>) -> (Push, Option<(u64, u32)>) {
        let mut push = self.base(rect);
        match mask {
            Mask::Corners(radii) => push.radii = radii4(radii),
            Mask::Rounded { top, bottom } => {
                push.radii = [top as f32, top as f32, bottom as f32, bottom as f32];
            }
            Mask::Surface(layer) => {
                push.params[0] = 1.0;
                push.extra = [layer.x as f32, layer.y as f32, 0.0, 0.0];
                return (push, Some((layer.client_id, layer.surface_id)));
            }
        }
        (push, None)
    }

    pub fn glass_from_cache(&mut self, rect: Rect, mask: Mask<'_>) {
        if !self.visible(rect) {
            return;
        }
        let Some((image, rebuilds)) = self.glass.take() else {
            return;
        };
        let (mut push, mask_surface) = self.glass_push(rect, mask);
        push.params[1] = 1.0;
        push.extra2 = [0.0, 0.0, 4.0, 0.0];
        self.draw_glass(&image, mask_surface, &push);
        self.glass = Some((image, rebuilds));
    }

    fn draw_glass(&mut self, blurred: &Image, mask_surface: Option<(u64, u32)>, push: &Push) {
        match mask_surface {
            Some(key) => {
                let Some(surface) = self.surfaces.remove(&key) else {
                    return;
                };
                self.draw(|p| &p.glass, &[blurred, &surface.image], push);
                self.surfaces.insert(key, surface);
            }
            None => self.draw(|p| &p.glass, &[blurred], push),
        }
    }

    pub fn glass_live(&mut self, rect: Rect, radius: u32, mask: Mask<'_>) {
        if radius == 0 || !self.visible(rect) {
            return;
        }
        let full = Rect {
            x: 0,
            y: 0,
            width: self.size.0,
            height: self.size.1,
        };
        let Some(region) = rect.intersect(full) else {
            return;
        };
        let factor = if radius >= 8 { 4 } else { 2 };
        let small = (
            region.width.div_ceil(factor),
            region.height.div_ceil(factor),
        );
        let pair = match self.blur_pair(small) {
            Ok(index) => index,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let box_radius = (radius / factor / 2).max(1) as f32;
        let small_rect = Rect {
            x: 0,
            y: 0,
            width: small.0,
            height: small.1,
        };
        let small_push = Push {
            rect: rect4(small_rect),
            viewport: [small.0 as f32, small.1 as f32, 0.0, 0.0],
            shape: rect4(small_rect),
            ..Push::default()
        };
        let clip = self.clip;
        let Some(frame) = self.frame.as_mut() else {
            return;
        };
        let target = &self.targets[self.current].image;
        let [first, second] = &self.blur[pair].images;
        // Down to the small image, straight from what is drawn so far.
        frame.render(first, (0, 0, small.0, small.1), None);
        let mut push = small_push;
        push.params = [0.0, factor as f32, 0.0, 0.0];
        push.extra = [region.x as f32, region.y as f32, 0.0, 0.0];
        frame.draw(&self.pipelines.downsample, &[target], &push.bytes());
        for _ in 0..3 {
            for (source, destination, direction) in [(first, second, 0.0), (second, first, 1.0)] {
                frame.render(destination, (0, 0, small.0, small.1), None);
                let mut push = small_push;
                push.params = [0.0, box_radius, direction, 0.0];
                frame.draw(&self.pipelines.blur, &[source], &push.bytes());
            }
        }
        frame.render(target, (0, 0, self.size.0, self.size.1), None);
        frame.scissor(clip.x, clip.y, clip.width, clip.height);
        let (mut push, mask_surface) = self.glass_push(rect, mask);
        push.params[1] = SATURATION;
        push.extra2 = [region.x as f32, region.y as f32, factor as f32, 0.0];
        let pair = self.blur.remove(pair);
        self.draw_glass(&pair.images[0], mask_surface, &push);
        self.blur.push(pair);
    }

    fn blur_pair(&mut self, size: (u32, u32)) -> io::Result<usize> {
        let serial = self.serial;
        if let Some(index) = self.blur.iter().position(|pair| pair.size == size) {
            self.blur[index].last_used = serial;
            return Ok(index);
        }
        // Bounded: a handful of distinct glass regions per screen.
        if self.blur.len() >= 8
            && let Some(oldest) =
                (0..self.blur.len()).min_by_key(|&index| self.blur[index].last_used)
        {
            self.blur.remove(oldest);
        }
        let image = || self.device.create_image(size.0, size.1, Format::Argb8888);
        self.blur.push(BlurPair {
            size,
            images: [image()?, image()?],
            last_used: serial,
        });
        Ok(self.blur.len() - 1)
    }

    pub fn patch(&mut self, rect: Rect, key: u64, draw: &mut dyn FnMut(&mut Canvas<'_>, i32, i32)) {
        if rect.width == 0 || rect.height == 0 || !self.visible(rect) {
            return;
        }
        let key = key ^ (u64::from(rect.width) << 40) ^ (u64::from(rect.height) << 20);
        if !self.patches.contains_key(&key) {
            let pixels = rect.width as usize * rect.height as usize;
            self.scratch.clear();
            self.scratch.resize(pixels, 0);
            draw(
                &mut Canvas::new(&mut self.scratch, rect.width, rect.height),
                -rect.x,
                -rect.y,
            );
            let uploaded = self
                .device
                .create_image(rect.width, rect.height, Format::Argb8888)
                .and_then(|image| {
                    let frame = self.frame.as_mut().expect("visible() checked the frame");
                    frame.upload(
                        &image,
                        0,
                        0,
                        rect.width,
                        rect.height,
                        &self.scratch,
                        rect.width as usize,
                    )?;
                    Ok(image)
                });
            // The scratch buffer is only needed while drawing a new patch.
            if self.scratch.capacity() > 1 << 20 {
                self.scratch = Vec::new();
            }
            match uploaded {
                Ok(image) => {
                    self.patches.insert(
                        key,
                        CachedTexture {
                            image,
                            last_used: self.serial,
                            bytes: pixels * 4,
                        },
                    );
                }
                Err(error) => {
                    self.error = Some(error);
                    return;
                }
            }
        }
        let Some(mut cached) = self.patches.remove(&key) else {
            return;
        };
        cached.last_used = self.serial;
        let mut push = self.base(rect);
        push.extra = [rect.width as f32, rect.height as f32, 0.0, 0.0];
        self.draw(|p| &p.texture, &[&cached.image], &push);
        self.patches.insert(key, cached);
    }
}

fn buffer_size(layer: &SurfaceLayer) -> (u32, u32) {
    layer
        .decoration
        .as_ref()
        .and_then(|decoration| decoration.buffer_size)
        .unwrap_or((layer.width, layer.height))
}

/// A backend that renders through the GPU into an offscreen target, for
/// tests and benchmarks. `present` waits until the GPU has finished.
pub struct OffscreenBackend {
    pub gpu: GpuPainter,
    /// The target read back by [`Backend::framebuffer`] (captures only).
    readback: Vec<u32>,
    /// Time spent waiting for the GPU (not CPU work).
    pub waited: std::time::Duration,
    /// Handed to clients like the DRM backend's, so a session here sees
    /// the same startup events as on a display.
    keymap: Option<crate::desktop::Keymap>,
}

impl OffscreenBackend {
    pub fn new(gpu: GpuPainter) -> Self {
        Self {
            gpu,
            readback: Vec::new(),
            waited: std::time::Duration::ZERO,
            keymap: crate::drm::builtin_keymap().ok(),
        }
    }
}

impl crate::desktop::Backend for OffscreenBackend {
    fn size(&self) -> (u32, u32) {
        self.gpu.size()
    }
    fn resize(&mut self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }
    /// Reads the target back, blocking: for captures, never per frame.
    fn framebuffer(&mut self) -> &mut [u32] {
        self.readback = self.gpu.read_target(0).unwrap_or_default();
        &mut self.readback
    }
    fn painter(&mut self) -> crate::paint::Painter<'_> {
        crate::paint::Painter::Gpu(&mut self.gpu)
    }
    fn present(&mut self, _: &[Rect], _: std::time::Duration) -> io::Result<()> {
        if let Some(fence) = self.gpu.finish()? {
            let started = std::time::Instant::now();
            let mut fds = [crystal_sys::poll::PollFd::readable(
                crystal_sys::fd::AsFd::as_fd(&fence),
            )];
            crystal_sys::poll::wait(&mut fds, None)?;
            self.waited += started.elapsed();
        }
        Ok(())
    }
    fn client_buffer_formats(&self) -> Option<(u64, &[(u32, u64)])> {
        self.gpu.client_buffer_formats()
    }
    fn take_keymap(&mut self) -> Option<crate::desktop::Keymap> {
        self.keymap.take()
    }
    fn poll_event(&mut self) -> io::Result<Option<crate::desktop::InputEvent>> {
        Ok(None)
    }
    fn monotonic(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{
        Backend, DecorationMetadata, DesktopState, HeadlessBackend, InputEvent, LayerKind,
        write_ppm,
    };
    use crystal_renderer::{GlassKind, GlassRegion};

    fn layer(
        client_id: u64,
        kind: LayerKind,
        rect: Rect,
        pixels: Vec<u32>,
        argb: bool,
        glass: Vec<GlassRegion>,
    ) -> SurfaceLayer {
        SurfaceLayer {
            client_id,
            surface_id: 1,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            pixels: pixels.into(),
            kind,
            argb,
            decoration: (kind == LayerKind::Application).then(|| DecorationMetadata {
                title: format!("Window {client_id}"),
                app_id: "crystal-onyx".into(),
                focused: client_id == 4,
                buffer_size: Some((rect.width, rect.height)),
                ..DecorationMetadata::default()
            }),
            glass_regions: glass.into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
        }
    }

    fn scene(w: u32, h: u32, window_x: i32) -> Vec<SurfaceLayer> {
        let wallpaper = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                0xff00_0000 | ((x * 255 / w) << 16) | ((y * 255 / h) << 8) | ((x ^ y) & 0x7f)
            })
            .collect();
        let mut icons = vec![0u32; (w * h) as usize];
        for y in 40..72 {
            icons[(y * w + 30) as usize..(y * w + 62) as usize].fill(0xc0b0_8030);
        }
        let back = Rect {
            x: 60,
            y: 60,
            width: 300,
            height: 220,
        };
        let front = Rect {
            x: window_x,
            y: 140,
            width: 260,
            height: 180,
        };
        let full = |r: Rect, kind| GlassRegion {
            rect: Rect { x: 0, y: 0, ..r },
            radius: 0,
            kind,
        };
        let text: Vec<u32> = (0..front.width * front.height)
            .map(|i| {
                if (i / front.width) % 20 < 3 && i % front.width > 20 {
                    0xe0e0_e0e0
                } else {
                    0x2010_1010
                }
            })
            .collect();
        let mut panel = vec![0u32; (w * 40) as usize];
        for y in 6..34 {
            panel[(y * w + 8) as usize..(y * w + w - 8) as usize].fill(0x6010_1018);
        }
        vec![
            layer(
                1,
                LayerKind::Wallpaper,
                Rect {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                },
                wallpaper,
                false,
                vec![],
            ),
            layer(
                2,
                LayerKind::Desktop,
                Rect {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                },
                icons,
                true,
                vec![],
            ),
            layer(
                3,
                LayerKind::Application,
                back,
                vec![0x4020_3040; (back.width * back.height) as usize],
                true,
                vec![full(back, GlassKind::Read)],
            ),
            layer(
                4,
                LayerKind::Application,
                front,
                text,
                true,
                vec![full(front, GlassKind::Onyx)],
            ),
            layer(
                5,
                LayerKind::Panel,
                Rect {
                    x: 0,
                    y: h as i32 - 40,
                    width: w,
                    height: 40,
                },
                panel,
                true,
                vec![],
            ),
        ]
    }

    fn compare(software: &[u32], gpu: &[u32]) -> (f64, f64, u32) {
        let mut total = 0u64;
        let mut far = 0usize;
        let mut worst = 0u32;
        for (a, b) in software.iter().zip(gpu) {
            for shift in [0, 8, 16] {
                let d = ((a >> shift) & 255).abs_diff((b >> shift) & 255);
                total += u64::from(d);
                worst = worst.max(d);
                if d > 24 {
                    far += 1;
                }
            }
        }
        let channels = software.len() as f64 * 3.0;
        (total as f64 / channels, far as f64 / channels, worst)
    }

    #[test]
    fn gpu_frames_match_the_software_reference() {
        let device = match Device::open(None, true) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (480, 360);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let mut gpu_backend = OffscreenBackend::new(gpu);
        let mut software_backend = HeadlessBackend::new(w, h).unwrap();
        let mut on_gpu = DesktopState::new(w, h);
        let mut on_cpu = DesktopState::new(w, h);
        for desktop in [&mut on_gpu, &mut on_cpu] {
            desktop.set_blur_radius(28);
        }
        let dump = std::env::var_os("CRYSTAL_GPU_DIFF_DIR").map(std::path::PathBuf::from);
        for (frame, x) in [(0, 150), (1, 158), (2, 40)] {
            for (desktop, backend) in [
                (&mut on_gpu, &mut gpu_backend as &mut dyn std::any::Any),
                (&mut on_cpu, &mut software_backend as &mut dyn std::any::Any),
            ] {
                desktop.set_layers(scene(w, h, x));
                desktop.handle_input(InputEvent::PointerMotion {
                    x: 200.0 + f64::from(frame),
                    y: 200.0,
                });
                if let Some(backend) = backend.downcast_mut::<OffscreenBackend>() {
                    desktop.render(backend).unwrap();
                } else if let Some(backend) = backend.downcast_mut::<HeadlessBackend>() {
                    desktop.render(backend).unwrap();
                }
            }
            let gpu_pixels = gpu_backend.gpu.read_target(0).unwrap();
            let cpu_pixels = software_backend.framebuffer().to_vec();
            if let Some(dir) = &dump {
                write_ppm(&dir.join(format!("gpu-{frame}.ppm")), &gpu_pixels, w, h).unwrap();
                write_ppm(&dir.join(format!("cpu-{frame}.ppm")), &cpu_pixels, w, h).unwrap();
            }
            let (mean, far, worst) = compare(&cpu_pixels, &gpu_pixels);
            eprintln!(
                "frame {frame}: mean channel difference {mean:.3}, {:.3}% far, worst {worst}",
                far * 100.0
            );
            assert!(mean < 2.0, "frame {frame}: mean difference {mean}");
            assert!(
                far < 0.01,
                "frame {frame}: {:.2}% of channels differ by more than 24",
                far * 100.0
            );
        }
    }

    /// A client dma-buf is sampled in place and matches the same pixels
    /// sent through SHM to the software renderer, before and after the
    /// client draws new contents into it.
    #[test]
    fn client_dmabufs_draw_like_shm_buffers() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let Some(&modifier) = device.scanout_modifiers(Format::Argb8888).first() else {
            eprintln!("skipping: no shareable layout");
            return;
        };
        let (w, h) = (320, 240);
        let window = Rect {
            x: 40,
            y: 50,
            width: 200,
            height: 120,
        };
        // The "client" renders into an image it exported as a dma-buf.
        let (client_image, dmabuf) = device
            .create_scanout(window.width, window.height, Format::Argb8888, modifier)
            .unwrap();
        let client = |pixels: &[u32]| {
            let mut frame = device.begin_frame().unwrap();
            frame
                .upload(
                    &client_image,
                    0,
                    0,
                    window.width,
                    window.height,
                    pixels,
                    window.width as usize,
                )
                .unwrap();
            if let Some(fence) = frame.submit().unwrap() {
                let mut fds = [crystal_sys::poll::PollFd::readable(fence.as_fd())];
                crystal_sys::poll::wait(&mut fds, None).unwrap();
            }
        };
        let buffer = Arc::new(ClientBuffer { dmabuf });
        let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let mut gpu_backend = OffscreenBackend::new(gpu);
        let mut software_backend = HeadlessBackend::new(w, h).unwrap();
        let mut on_gpu = DesktopState::new(w, h);
        let mut on_cpu = DesktopState::new(w, h);
        let mut history = DamageHistory::default().after(Rect {
            x: 0,
            y: 0,
            width: window.width,
            height: window.height,
        });
        for frame in 0..2u32 {
            let contents: Vec<u32> = (0..window.width * window.height)
                .map(|i| {
                    let (x, y) = (i % window.width, i / window.width);
                    0xff00_0000 | ((x + frame * 40) & 255) << 16 | (y & 255) << 8 | 0x40
                })
                .collect();
            client(&contents);
            if frame > 0 {
                history = history.after(Rect {
                    x: 0,
                    y: 0,
                    width: window.width,
                    height: window.height,
                });
            }
            let wallpaper = layer(
                1,
                LayerKind::Wallpaper,
                Rect {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                },
                vec![0xff20_3040; (w * h) as usize],
                false,
                vec![],
            );
            let mut shm = layer(4, LayerKind::Application, window, contents, true, vec![]);
            shm.history = history.clone();
            let mut shared = shm.clone();
            shared.pixels = Arc::from([]);
            shared.dmabuf = Some(Arc::clone(&buffer));
            on_cpu.set_layers(vec![wallpaper.clone(), shm]);
            on_gpu.set_layers(vec![wallpaper, shared]);
            on_cpu.render(&mut software_backend).unwrap();
            on_gpu.render(&mut gpu_backend).unwrap();
            let (mean, far, worst) = compare(
                software_backend.framebuffer(),
                &gpu_backend.gpu.read_target(0).unwrap(),
            );
            eprintln!(
                "frame {frame}: mean {mean:.3}, {:.3}% far, worst {worst}",
                far * 100.0
            );
            assert!(mean < 1.0, "frame {frame}: mean difference {mean}");
            assert!(far < 0.005, "frame {frame}: {:.2}% far", far * 100.0);
        }
        assert_eq!(gpu_backend.gpu.imports.len(), 1);
    }

    /// A draw whose texture changed this frame closes and reopens the
    /// rendering pass for its layout transition; the damage clip must
    /// survive that. Otherwise a translucent window outside the damage is
    /// blended over itself again (hovering a sidebar button lightened the
    /// whole sidebar).
    #[test]
    fn draws_after_a_texture_upload_stay_inside_the_clip() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (64, 64);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        gpu.clear_to_black().unwrap();
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let glass = GlassCache::default();
        let translucent = vec![0x8040_4040; (w * h) as usize];
        let mut window = layer(
            1,
            LayerKind::Application,
            full,
            translucent.clone(),
            true,
            vec![],
        );
        let frame = |gpu: &mut GpuPainter, window: &SurfaceLayer, clip: Rect| {
            gpu.prepare(vec![clip], std::slice::from_ref(window), &glass)
                .unwrap();
            gpu.set_clip(clip);
            gpu.window(window, (w, h), 0, 0);
            gpu.finish().unwrap();
            gpu.read_target(0).unwrap()
        };
        let before = frame(&mut gpu, &window, full);
        // New contents: the next draw samples a freshly uploaded texture.
        let damage = Rect {
            x: 8,
            y: 8,
            width: 8,
            height: 8,
        };
        window.pixels = translucent.into();
        window.history = window.history.after(damage);
        let after = frame(&mut gpu, &window, damage);
        for y in 0..h {
            for x in 0..w {
                let inside = (8..16).contains(&x) && (8..16).contains(&y);
                let index = (y * w + x) as usize;
                assert!(
                    inside || before[index] == after[index],
                    "({x}, {y}) outside the clip changed: {:08x} -> {:08x}",
                    before[index],
                    after[index]
                );
            }
        }
    }

    /// What the display reads from a scan-out target (the exported dma-buf,
    /// imported again with its modifier) must be the frame the GPU drew.
    #[test]
    fn scanout_targets_hold_the_frame_for_the_display() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (320, 240);
        for modifier in device.scanout_modifiers(Format::Xrgb8888) {
            let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
            let dmabuf = gpu.add_scanout_target(Format::Xrgb8888, modifier).unwrap();
            gpu.clear_to_black().unwrap();
            let mut backend = OffscreenBackend::new(gpu);
            let mut desktop = DesktopState::new(w, h);
            desktop.set_layers(scene(w, h, 40));
            desktop.render(&mut backend).unwrap();
            let drawn = backend.gpu.read_target(0).unwrap();
            let shown = device
                .read_pixels(&device.import_dmabuf(&dmabuf.borrow()).unwrap())
                .unwrap();
            let lit = shown.iter().filter(|&&p| p & 0x00ff_ffff != 0).count();
            let (mean, _, worst) = compare(&drawn, &shown);
            eprintln!("modifier {modifier:#x}: {lit} lit pixels, mean {mean:.3}, worst {worst}");
            assert!(
                lit > (w * h / 2) as usize,
                "modifier {modifier:#x}: display sees black"
            );
            assert!(
                mean < 0.5,
                "modifier {modifier:#x}: display sees another image"
            );
        }
    }
}

#[cfg(test)]
mod shader_tests {
    /// The committed SPIR-V must come from the committed GLSL.
    #[test]
    fn committed_spirv_matches_the_glsl() {
        let directory = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders"));
        let output =
            std::env::temp_dir().join(format!("crystal-shader-check-{}", std::process::id()));
        for shader in [
            "quad.vert",
            "solid.frag",
            "texture.frag",
            "glass.frag",
            "downsample.frag",
            "blur.frag",
        ] {
            let status = std::process::Command::new("glslc")
                .args(["--target-env=vulkan1.3", "-O", "-o"])
                .arg(&output)
                .arg(directory.join(shader))
                .status();
            let Ok(status) = status else {
                eprintln!("skipping: glslc is not installed");
                return;
            };
            assert!(status.success(), "{shader} does not compile");
            let fresh = std::fs::read(&output).unwrap();
            let committed = std::fs::read(directory.join(format!("{shader}.spv"))).unwrap();
            assert!(
                fresh == committed,
                "shaders/{shader}.spv is stale; see shaders/README.md"
            );
        }
        let _ = std::fs::remove_file(output);
    }
}
