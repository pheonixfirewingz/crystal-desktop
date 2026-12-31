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
//! - HDR (BT.2100 PQ) output composes into one half-float buffer in
//!   extended sRGB, so SDR content blends exactly as on an SDR display,
//!   then encodes the damaged part into 10-bit scan-out images. The
//!   buffer exists only while HDR is on.
//! - The magnifier and colour filter work the same way (with a plain
//!   buffer in SDR): the last pass enlarges and filters, and moving the
//!   magnifier runs only that pass. Also only while they are on.
//! - Colour-managed client surfaces (`wp_color_management_v1`) are
//!   converted into the composition space as they are sampled, with HDR
//!   highlights compressed into what the output can show.
//!
//! Every cache is bounded and evicted by age.

use crate::desktop::{
    ClientBuffer, ColorPrimaries, DamageHistory, SurfaceColor, SurfaceLayer, Transfer,
};
use crate::inner::PatchedPixels;
use crate::paint::Mask;
use crate::view::ScreenView;
use crystal_renderer::color::ColorFilter;
use crystal_renderer::{Canvas, CornerRadii, GlassCache, Rect, ScrolledPixels};
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::gpu::{Blend, CopiedPart, Device, Dmabuf, Format, Frame, Image, Pipeline};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const QUAD: &[u8] = include_bytes!("../shaders/quad.vert.spv");
const SOLID: &[u8] = include_bytes!("../shaders/solid.frag.spv");
const TEXTURE: &[u8] = include_bytes!("../shaders/texture.frag.spv");
const GLASS: &[u8] = include_bytes!("../shaders/glass.frag.spv");
const DOWNSAMPLE: &[u8] = include_bytes!("../shaders/downsample.frag.spv");
const BLUR: &[u8] = include_bytes!("../shaders/blur.frag.spv");
const ENCODE: &[u8] = include_bytes!("../shaders/encode.frag.spv");
const WALLPAPER: &[u8] = include_bytes!("../shaders/wallpaper.frag.spv");
/// A display that reports no peak luminance is assumed to reach this.
const DEFAULT_PEAK_NITS: f32 = 1000.0;
/// White of an SDR output, for converting HDR surfaces to it (BT.2408).
const SDR_WHITE_NITS: f32 = 203.0;

/// Patches kept at most, by count and bytes; the least recently used go.
const MAX_PATCHES: usize = 128;
const MAX_PATCH_BYTES: usize = 4 << 20;
/// Scaled pixel textures kept at most, by count and bytes.
const MAX_PIXEL_TEXTURES: usize = 32;
const MAX_PIXEL_TEXTURE_BYTES: usize = 16 << 20;
/// Frames an unused cached texture survives.
const CACHE_FRAMES: u64 = 120;
/// Glass saturation from the spec (the cache is saturated on the CPU).
const SATURATION: f32 = 1.7;

fn words(spirv: &[u8]) -> Vec<u32> {
    spirv
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().expect("four bytes")))
        .collect()
}

struct Pipelines {
    solid: Pipeline,
    texture: Pipeline,
    /// The texture shader without blending, for opaque surfaces that cover
    /// their whole quad (the wallpaper): no framebuffer read.
    opaque: Pipeline,
    wallpaper: Pipeline,
    glass: Pipeline,
    downsample: Pipeline,
    blur: Pipeline,
}

/// The composition pipelines for the HDR buffer.
struct HdrPipelines {
    solid: Pipeline,
    texture: Pipeline,
    opaque: Pipeline,
    wallpaper: Pipeline,
    glass: Pipeline,
}

impl HdrPipelines {
    fn new(device: &Device) -> io::Result<Self> {
        let quad = words(QUAD);
        let pipeline = |fragment: &[u8], blend, target| {
            device.create_pipeline_for(&quad, &words(fragment), blend, target)
        };
        let compose = Format::Abgr16161616f;
        Ok(Self {
            solid: pipeline(SOLID, Blend::Over, compose)?,
            texture: pipeline(TEXTURE, Blend::Over, compose)?,
            opaque: pipeline(TEXTURE, Blend::Replace, compose)?,
            wallpaper: pipeline(WALLPAPER, Blend::Replace, compose)?,
            glass: pipeline(GLASS, Blend::Over, compose)?,
        })
    }
}

/// How the output shows HDR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrEncoding {
    /// Luminance of SDR white (the desktop), cd/m².
    pub sdr_white_nits: f32,
    /// The display's peak luminance, cd/m²; `None` when it does not say.
    pub peak_nits: Option<f32>,
    /// Night Light's Bradford LMS chromatic-adaptation gains (`[1; 3]`: off).
    pub gains: [f32; 3],
}

struct Hdr {
    encoding: HdrEncoding,
    pipelines: HdrPipelines,
    /// The scan-out format the encode pipeline writes.
    scanout: Format,
}

/// Composition into a buffer of its own (HDR, or a [`ScreenView`] that
/// changes the picture): the buffer every draw goes to, and what the
/// encode pass must bring to the scan-out image this frame.
struct Post {
    compose: Target,
    pipeline: Pipeline,
    encode: Vec<Rect>,
}

impl Post {
    fn new(
        device: &Device,
        (width, height): (u32, u32),
        compose: Format,
        scanout: Format,
    ) -> io::Result<Self> {
        Ok(Self {
            compose: Target {
                image: device.create_image(width, height, compose)?,
                fresh: true,
            },
            pipeline: device.create_pipeline_for(
                &words(QUAD),
                &words(ENCODE),
                Blend::Replace,
                scanout,
            )?,
            encode: Vec::new(),
        })
    }
}

impl Pipelines {
    fn new(device: &Device) -> io::Result<Self> {
        let quad = words(QUAD);
        let pipeline =
            |fragment: &[u8], blend| device.create_pipeline(&quad, &words(fragment), blend);
        Ok(Self {
            solid: pipeline(SOLID, Blend::Over)?,
            texture: pipeline(TEXTURE, Blend::Over)?,
            opaque: pipeline(TEXTURE, Blend::Replace)?,
            wallpaper: pipeline(WALLPAPER, Blend::Replace)?,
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
    fn bytes(&self) -> [u8; 128] {
        let mut bytes = [0; 128];
        let values = [
            self.rect,
            self.viewport,
            self.color,
            self.radii,
            self.shape,
            self.params,
            self.extra,
            self.extra2,
        ];
        for (chunk, value) in bytes.chunks_exact_mut(4).zip(values.iter().flatten()) {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        bytes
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

/// How long the second texture of a scrolling window is kept for its next
/// step.
const SCROLL_TEXTURE_LIFETIME: Duration = Duration::from_millis(750);

/// Copies the texture `from`, moved as `scrolled` says, into `to`: the GPU
/// does in one pass what the CPU would upload again. Returns whether it
/// could.
fn move_texture(
    frame: &mut Frame,
    from: &Image,
    to: &Image,
    scrolled: &ScrolledPixels,
) -> io::Result<bool> {
    let full = Rect {
        x: 0,
        y: 0,
        width: from.width(),
        height: from.height(),
    };
    let part = |rect: Rect, by: (i32, i32)| CopiedPart {
        from: ((rect.x - by.0) as u32, (rect.y - by.1) as u32),
        to: (rect.x as u32, rect.y as u32),
        size: (rect.width, rect.height),
    };
    // What the move uncovers is drawn anew, but by the client's word only:
    // it gets its own old pixels, never what the texture's memory held.
    let still = full.around(scrolled.area).into_iter();
    let parts: Vec<CopiedPart> = still
        .chain(scrolled.uncovered())
        .filter(|rect| rect.width > 0 && rect.height > 0)
        .map(|rect| part(rect, (0, 0)))
        .chain(scrolled.target().map(|rect| part(rect, scrolled.by)))
        .collect();
    frame.copy_parts(from, to, &parts)
}

struct SurfaceTexture {
    image: Image,
    /// While the window scrolls: another as large, and when it was last
    /// used. Each step copies one into the other.
    other: Option<(Image, Instant)>,
    history: DamageHistory,
    /// Address of the pixels last uploaded (identity only, never read).
    pixels: usize,
    seen: u64,
    /// Changes whenever the contents do (see [`Record`]).
    content: u64,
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
    content: u64,
}

struct CachedTexture {
    image: Image,
    last_used: u64,
    bytes: usize,
    content: u64,
}

struct PixelTexture {
    image: Image,
    last_used: u64,
    bytes: usize,
    content: u64,
    /// Keeps the backing `Arc` allocation address unique while cached and lets
    /// eviction drop entries whose source pixels are gone.
    source: Weak<[u32]>,
}

/// A render target and whether it has ever been drawn.
struct Target {
    image: Image,
    fresh: bool,
}

/// Live-glass blur images are allocated in steps of this many (reduced)
/// pixels per side.
const BLUR_GRANULE: u32 = 16;

/// One live-glass region's blur, kept at reduced size (the passes
/// ping-pong through the painter's shared scratch image).
struct BlurPair {
    region: Rect,
    factor: u32,
    image: Image,
    last_used: u64,
    /// The backdrop the result was blurred from, when it is known exactly.
    backdrop: Option<u64>,
}

/// Which pipeline a draw uses.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Pipe {
    Solid,
    Texture,
    Opaque,
    Wallpaper,
    Glass,
}

/// One draw of the frame, for working out whether a live-glass backdrop is
/// what it was last frame. Every draw that sampled the same contents with
/// the same parameters in the same order paints the same pixels.
struct Record {
    /// Pixels the draw may change (its quad inside the clip).
    area: Rect,
    /// Every pixel of `area` is replaced, whatever was there.
    replaces: bool,
    /// The pipeline, push constants, and texture contents.
    hash: u64,
}

/// Mixes `value` into a 64-bit hash (FNV-style, cheap enough per draw).
fn mix(hash: u64, value: u64) -> u64 {
    (hash ^ value)
        .wrapping_mul(0x0100_0000_01b3)
        .rotate_left(29)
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
    pixel_textures: HashMap<(usize, usize), PixelTexture>,
    patches: HashMap<u64, CachedTexture>,
    /// The wallpaper glass texture, its cache's rebuild count, and content.
    glass: Option<(Image, u64, u64)>,
    blur: Vec<BlurPair>,
    /// The other half of every blur's ping-pong, as large as the largest
    /// blur needs; dropped with the last blur.
    blur_scratch: Option<Image>,
    /// This frame's draws (see [`Record`]).
    records: Vec<Record>,
    /// Source of content identities.
    next_content: u64,
    scratch: Vec<u32>,
    error: Option<io::Error>,
    /// The (fourcc, modifier) pairs clients may share as dma-bufs.
    client_formats: Vec<(u32, u64)>,
    /// Set while the output shows HDR.
    hdr: Option<Hdr>,
    /// Set while HDR or `view` needs the composed frame in its own buffer.
    post: Option<Post>,
    /// What the screen shows of the composed frame.
    view: ScreenView,
    /// Output pixels to bring up to date because `view` changed.
    view_damage: Vec<Rect>,
    /// Active adaptive side for per-pixel glass backdrop contrast clamping.
    glass_side: Option<crystal_renderer::Side>,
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
            blur_scratch: None,
            records: Vec::new(),
            next_content: 0,
            scratch: Vec::new(),
            error: None,
            client_formats,
            hdr: None,
            post: None,
            view: ScreenView::default(),
            view_damage: Vec::new(),
            glass_side: None,
        })
    }

    /// Switches HDR output on (frames compose into a half-float buffer and
    /// are encoded as PQ into scan-out targets of `scanout` format, which
    /// the caller creates) or off. Changing only the encoding re-encodes
    /// the whole frame.
    pub fn set_hdr(&mut self, encoding: Option<HdrEncoding>, scanout: Format) -> io::Result<()> {
        let Some(encoding) = encoding else {
            if self.hdr.is_some() {
                self.post = self.sdr_post()?;
                self.hdr = None;
                self.invalidate_targets();
            }
            return Ok(());
        };
        if let Some(hdr) = self.hdr.as_mut()
            && hdr.scanout == scanout
        {
            if hdr.encoding != encoding {
                hdr.encoding = encoding;
                // The scan-out images must be encoded again; the composed
                // frame itself is unchanged unless colour-managed surfaces
                // depend on the new white or peak.
                if let Some(post) = self.post.as_mut() {
                    post.compose.fresh = true;
                }
                for target in &mut self.targets {
                    target.fresh = true;
                }
            }
            return Ok(());
        }
        let post = Post::new(&self.device, self.size, Format::Abgr16161616f, scanout)?;
        let pipelines = HdrPipelines::new(&self.device)?;
        self.hdr = Some(Hdr {
            encoding,
            pipelines,
            scanout,
        });
        self.post = Some(post);
        self.invalidate_targets();
        Ok(())
    }

    /// The buffer `view` needs without HDR.
    fn sdr_post(&self) -> io::Result<Option<Post>> {
        if self.view.is_identity() {
            return Ok(None);
        }
        Post::new(&self.device, self.size, Format::Argb8888, Format::Argb8888).map(Some)
    }

    /// What the screen shows of the frames from the next one on.
    pub fn set_view(&mut self, view: ScreenView) -> io::Result<()> {
        if self.view == view {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.view, view);
        self.view_damage.extend(view.change_damage(&old, self.size));
        if self.hdr.is_none() && self.post.is_some() == view.is_identity() {
            self.post = match self.sdr_post() {
                Ok(post) => post,
                Err(error) => {
                    self.view = old;
                    return Err(error);
                }
            };
            self.invalidate_targets();
        }
        Ok(())
    }

    pub fn hdr_active(&self) -> bool {
        self.hdr.is_some()
    }

    /// Where draws go this frame: the HDR buffer, or the selected target.
    fn compose_image(&self) -> &Image {
        match &self.post {
            Some(post) => &post.compose.image,
            None => &self.targets[self.current].image,
        }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// A content identity never handed out before.
    fn fresh_content(&mut self) -> u64 {
        self.next_content += 1;
        self.next_content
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
        self.add_offscreen_target_in(Format::Argb8888)
    }

    /// [`Self::add_offscreen_target`] in `format` (10-bit for HDR tests).
    pub fn add_offscreen_target_in(&mut self, format: Format) -> io::Result<()> {
        let image = self.device.create_image(self.size.0, self.size.1, format)?;
        self.targets.push(Target { image, fresh: true });
        Ok(())
    }

    pub fn clear_targets(&mut self) {
        self.targets.clear();
        self.history.clear();
    }

    /// Marks every render target stale (for example after direct scan-out
    /// skipped composition), so the next composited frame redraws in full.
    pub fn invalidate_targets(&mut self) {
        for target in &mut self.targets {
            target.fresh = true;
        }
        if let Some(post) = self.post.as_mut() {
            post.compose.fresh = true;
        }
        self.history.clear();
    }

    #[cfg(test)]
    pub fn target_count(&self) -> usize {
        self.targets.len()
    }

    /// Selects the target the next frame renders into.
    pub fn select_target(&mut self, index: usize) {
        self.current = index.min(self.targets.len().saturating_sub(1));
    }

    /// Reads the composed frame back (blocking), without the magnifier
    /// and colour filter: for captures. `index` is the target it was shown
    /// with.
    pub fn read_scene(&self, index: usize) -> io::Result<Vec<u32>> {
        let mut pixels = Vec::new();
        self.read_scene_into(index, &mut pixels)?;
        Ok(pixels)
    }

    /// [`Self::read_scene`] into `pixels`, reusing its allocation.
    pub fn read_scene_into(&self, index: usize, pixels: &mut Vec<u32>) -> io::Result<()> {
        let Some(post) = self.post.as_ref().filter(|_| !self.view.is_identity()) else {
            return self.read_target_into(index, pixels);
        };
        if self.hdr.is_none() {
            return self.device.read_pixels_into(&post.compose.image, pixels);
        }
        // Extended sRGB, clamped to the range captures hold.
        let (width, height) = self.size;
        let image = self.device.create_image(width, height, Format::Argb8888)?;
        let mut frame = self.device.begin_frame()?;
        frame.render(&image, (0, 0, width, height), None);
        frame.scissor(0, 0, width, height);
        let mut push = self.base(Rect {
            x: 0,
            y: 0,
            width,
            height,
        });
        push.params[0] = 1.0;
        push.extra = [width as f32, height as f32, 0.0, 0.0];
        frame.draw(
            &self.pipelines.opaque,
            &[&post.compose.image],
            &push.bytes(),
        );
        frame.submit()?;
        self.device.read_pixels_into(&image, pixels)
    }

    /// Reads back the texture uploaded for surface `key` (blocking).
    pub fn read_surface(&self, key: (u64, u32)) -> Option<Vec<u32>> {
        let texture = self.surfaces.get(&key)?;
        let mut pixels = Vec::new();
        self.device
            .read_pixels_into(&texture.image, &mut pixels)
            .ok()?;
        Some(pixels)
    }

    /// Reads a target, what the screen shows, back (blocking): for tests
    /// and diagnostics. An HDR target is converted back to sRGB.
    pub fn read_target(&self, index: usize) -> io::Result<Vec<u32>> {
        let mut pixels = Vec::new();
        self.read_target_into(index, &mut pixels)?;
        Ok(pixels)
    }

    /// [`Self::read_target`] into `pixels`, reusing its allocation.
    pub fn read_target_into(&self, index: usize, pixels: &mut Vec<u32>) -> io::Result<()> {
        self.device
            .read_pixels_into(&self.targets[index].image, pixels)?;
        if let Some(hdr) = &self.hdr {
            decode_pq_pixels(pixels, hdr.encoding.sdr_white_nits);
        }
        Ok(())
    }

    /// Starts a frame: uploads changed surfaces and the glass cache, and
    /// returns the damage to compose, grown by whatever the selected target
    /// missed while other targets were shown.
    pub fn prepare(
        &mut self,
        damage: Vec<Rect>,
        layers: &[SurfaceLayer],
        glass: &GlassCache,
        extra_dmabufs: &[(Rect, &crate::phone::CardDmabuf)],
    ) -> io::Result<Vec<Rect>> {
        if self.targets.is_empty() {
            return Err(io::Error::other("gpu: no render target"));
        }
        self.serial += 1;
        self.error = None;
        self.records.clear();
        let mut frame = self.device.begin_frame()?;
        self.sync_surfaces(&mut frame, layers)?;
        for (_, card) in extra_dmabufs {
            self.sync_client_buffer(&mut frame, card.id, &card.buffer, &card.history)?;
        }
        self.sync_glass(&mut frame, glass)?;
        let full = Rect {
            x: 0,
            y: 0,
            width: self.size.0,
            height: self.size.1,
        };
        // Targets hold what the screen shows, so their history does too.
        // The oldest entry's vector is reused (no allocation per frame).
        let mut shown = if self.history.len() >= self.targets.len() {
            self.history.pop_back().unwrap_or_default()
        } else {
            Vec::new()
        };
        shown.clear();
        if self.post.is_some() {
            shown.extend(self.view.output_damage(&damage, self.size));
            shown.append(&mut self.view_damage);
        } else {
            shown.extend_from_slice(&damage);
        }
        self.view_damage.clear();
        // What this target must redraw: `shown` and what older frames
        // changed since it was last current.
        let mut post_damage = None;
        let mut composed = match self.post.as_mut() {
            Some(post) => {
                let mut composed = std::mem::take(&mut post.encode);
                composed.clear();
                composed.extend_from_slice(&shown);
                post_damage = Some(damage);
                composed
            }
            // Without a post pass `shown` is `damage`.
            None => damage,
        };
        let target = &mut self.targets[self.current];
        if target.fresh {
            composed.clear();
            composed.push(full);
            target.fresh = false;
        } else {
            let age = self.targets.len() - 1;
            if self.history.len() < age {
                composed.clear();
                composed.push(full);
            } else {
                for older in self.history.iter().take(age) {
                    composed.extend_from_slice(older);
                }
            }
        }
        self.history.push_front(shown);
        self.history.truncate(self.targets.len());
        // A composition buffer is always current (there is only one), so
        // only this frame's damage is drawn; the scan-out image catches up
        // in the encode pass.
        let mut clear_compose = false;
        if let Some(post) = self.post.as_mut() {
            post.encode = composed;
            composed = if std::mem::take(&mut post.compose.fresh) {
                clear_compose = true;
                post.encode.clear();
                post.encode.push(full);
                vec![full]
            } else {
                post_damage.unwrap_or_default()
            };
        }
        // Acquire foreign client dma-bufs that intersect this frame's damage
        // before opening the rendering pass, avoiding a mid-pass suspend.
        for layer in layers {
            let Some(buffer) = &layer.dmabuf else {
                continue;
            };
            let bounds = Rect {
                x: layer.x,
                y: layer.y,
                width: layer.width,
                height: layer.height,
            };
            if !composed.iter().any(|rect| rect.intersect(bounds).is_some()) {
                continue;
            }
            let address = Arc::as_ptr(buffer) as usize;
            if let Some(image) = self
                .imports
                .get(&address)
                .and_then(|import| import.image.as_ref())
            {
                frame.prepare_sample(image);
            }
        }
        for &(bounds, card) in extra_dmabufs {
            if !composed.iter().any(|rect| rect.intersect(bounds).is_some()) {
                continue;
            }
            let address = Arc::as_ptr(&card.buffer) as usize;
            if let Some(image) = self
                .imports
                .get(&address)
                .and_then(|import| import.image.as_ref())
            {
                frame.prepare_sample(image);
            }
        }
        frame.render(
            self.compose_image(),
            (0, 0, self.size.0, self.size.1),
            clear_compose.then_some([0.0, 0.0, 0.0, 1.0]),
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
        let mut frame = frame;
        if let Some(post) = &self.post {
            self.encode(&mut frame, post);
        }
        let fence = frame.submit()?;
        self.evict();
        Ok(fence)
    }

    /// The last pass: the composed frame, as `view` shows it, into the
    /// scan-out image.
    fn encode(&self, frame: &mut Frame, post: &Post) {
        let (width, height) = self.size;
        frame.render(
            &self.targets[self.current].image,
            (0, 0, width, height),
            None,
        );
        let view = &self.view;
        let matrix = view.filter.matrix();
        let row = |index: usize| {
            let [r, g, b] = matrix[index].map(|value| value as f32);
            [r, g, b, 0.0]
        };
        let mut push = self.base(Rect {
            x: 0,
            y: 0,
            width,
            height,
        });
        push.color = row(0);
        push.radii = row(1);
        push.shape = row(2);
        push.params[1] = match view.filter {
            ColorFilter::Off => 0.0,
            filter if filter.inverts() => 2.0,
            _ => 1.0,
        };
        push.params[2] = 1.0;
        push.extra = [1.0, 1.0, 1.0, 0.0];
        if let Some(hdr) = &self.hdr {
            let [r, g, b] = hdr.encoding.gains;
            push.params[0] = hdr.encoding.sdr_white_nits;
            push.extra = [r, g, b, 0.0];
        }
        let textures = [&post.compose.image];
        let mut enlarged = push;
        enlarged.params[2] = view.zoom;
        enlarged.extra2 = [view.origin.0, view.origin.1, 0.0, 0.0];
        if let Some(lens) = view.lens {
            enlarged.rect = rect4(lens.rect);
            enlarged.params[3] = lens.border as f32;
            enlarged.extra[3] = lens.color as f32;
        }
        let zoomed = view.zoom > 1.0;
        for rect in &post.encode {
            frame.scissor(rect.x, rect.y, rect.width, rect.height);
            if !zoomed || view.lens.is_some() {
                frame.draw(&post.pipeline, &textures, &push.bytes());
            }
            if zoomed {
                frame.draw(&post.pipeline, &textures, &enlarged.bytes());
            }
        }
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
        if let Some(post) = self.post.as_mut() {
            post.compose.fresh = true;
        }
        // Its uploads never ran, so no cached texture can be trusted.
        self.surfaces.clear();
        self.client_frames.clear();
        self.pixel_textures.clear();
        self.patches.clear();
        self.glass = None;
        self.blur.clear();
        self.blur_scratch = None;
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
        self.pixel_textures.retain(|_, cached| {
            cached.source.strong_count() > 0 && serial - cached.last_used < CACHE_FRAMES
        });
        let mut pixel_bytes: usize = self.pixel_textures.values().map(|tex| tex.bytes).sum();
        while self.pixel_textures.len() > MAX_PIXEL_TEXTURES
            || pixel_bytes > MAX_PIXEL_TEXTURE_BYTES
        {
            let Some((&oldest, _)) = self
                .pixel_textures
                .iter()
                .min_by_key(|(_, tex)| tex.last_used)
            else {
                break;
            };
            if let Some(tex) = self.pixel_textures.remove(&oldest) {
                pixel_bytes = pixel_bytes.saturating_sub(tex.bytes);
            }
        }
        self.blur
            .retain(|pair| serial - pair.last_used < CACHE_FRAMES);
        if self.blur.is_empty() {
            self.blur_scratch = None;
        }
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

    /// Whether `(client, surface)` already has an uploaded GPU texture
    /// matching `history`, so its CPU pixel buffer can be released.
    pub fn has_uploaded(&self, key: (u64, u32), history: &DamageHistory) -> bool {
        history.commit > 0
            && self
                .surfaces
                .get(&key)
                .is_some_and(|surface| surface.history == *history)
    }

    fn sync_surfaces(&mut self, frame: &mut Frame, layers: &[SurfaceLayer]) -> io::Result<()> {
        for layer in layers {
            let key = (layer.client_id, layer.surface_id);
            if let Some(buffer) = &layer.dmabuf {
                self.sync_client_buffer(frame, key, buffer, &layer.history)?;
                continue;
            }
            let (width, height) = buffer_size(layer);
            if width == 0 || height == 0 {
                continue;
            }
            if let Some(patched) = &layer.patched {
                self.sync_patched(frame, key, patched, &layer.history)?;
                continue;
            }
            if layer.pixels.is_empty() {
                if let Some(surface) = self.surfaces.get_mut(&key)
                    && (surface.image.width(), surface.image.height()) == (width, height)
                    && surface.history == layer.history
                {
                    surface.seen = self.serial;
                }
                continue;
            }
            if layer.pixels.len() < width as usize * height as usize {
                continue;
            }
            let address = layer.pixels.as_ptr() as usize;
            let stale = self.surfaces.get(&key).is_none_or(|surface| {
                (surface.image.width(), surface.image.height()) != (width, height)
            });
            if stale {
                let image = self.device.create_image(width, height, Format::Argb8888)?;
                frame.upload(&image, 0, 0, width, height, &layer.pixels, width as usize)?;
                let content = self.fresh_content();
                self.surfaces.insert(
                    key,
                    SurfaceTexture {
                        image,
                        other: None,
                        history: layer.history.clone(),
                        pixels: address,
                        seen: self.serial,
                        content,
                    },
                );
                continue;
            }
            let content = self.next_content + 1;
            let surface = self.surfaces.get_mut(&key).expect("checked above");
            surface.seen = self.serial;
            if surface.pixels == address && surface.history == layer.history {
                continue;
            }
            surface.content = content;
            self.next_content = content;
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

    /// Brings a scrolling window's texture up to date from the pixels it
    /// holds and what changed since.
    fn sync_patched(
        &mut self,
        frame: &mut Frame,
        key: (u64, u32),
        patched: &PatchedPixels,
        history: &DamageHistory,
    ) -> io::Result<()> {
        let content = self.fresh_content();
        let (width, height) = patched.size();
        let patches = self
            .surfaces
            .get(&key)
            .filter(|surface| (surface.image.width(), surface.image.height()) == (width, height))
            .and_then(|surface| patched.since(&surface.history));
        let (Some(patches), Some(surface)) = (patches, self.surfaces.get_mut(&key)) else {
            // The renderer was asked before (`can_patch`), so this is rare.
            let image = self.device.create_image(width, height, Format::Argb8888)?;
            let whole = patched.whole();
            frame.upload(&image, 0, 0, width, height, &whole, width as usize)?;
            self.surfaces.insert(
                key,
                SurfaceTexture {
                    image,
                    other: None,
                    history: history.clone(),
                    pixels: 0,
                    seen: self.serial,
                    content,
                },
            );
            return Ok(());
        };
        surface.seen = self.serial;
        if patches.is_empty() {
            return Ok(());
        }
        for patch in patches {
            if patch.scrolled.by != (0, 0) {
                let other = match surface.other.take() {
                    Some((other, _)) => other,
                    None => self.device.create_image(width, height, Format::Argb8888)?,
                };
                if !move_texture(frame, &surface.image, &other, &patch.scrolled)? {
                    return Err(io::Error::other("gpu: a window was drawn before it moved"));
                }
                let before = std::mem::replace(&mut surface.image, other);
                surface.other = Some((before, Instant::now()));
            }
            for (rect, pixels) in patch.pieces() {
                frame.upload(
                    &surface.image,
                    rect.x as u32,
                    rect.y as u32,
                    rect.width,
                    rect.height,
                    pixels,
                    rect.width as usize,
                )?;
            }
        }
        surface.history = history.clone();
        surface.pixels = 0;
        surface.content = content;
        Ok(())
    }

    /// Whether [`Self::has_uploaded`] some contents that `patched` changed.
    pub fn can_patch(&self, key: (u64, u32), patched: &PatchedPixels) -> bool {
        self.surfaces.get(&key).is_some_and(|surface| {
            (surface.image.width(), surface.image.height()) == patched.size()
                && patched.since(&surface.history).is_some()
        })
    }

    /// Releases the second textures of windows that stopped scrolling, and
    /// upload buffers. Returns when to call it again, or `None` when nothing
    /// is held.
    pub fn trim(&mut self, now: Instant) -> Option<Instant> {
        let (mut next, mut released) = (None, false);
        for surface in self.surfaces.values_mut() {
            let due = |used: Instant| used + SCROLL_TEXTURE_LIFETIME;
            if surface
                .other
                .take_if(|(_, used)| due(*used) <= now)
                .is_some()
            {
                released = true;
            }
            let at = surface.other.as_ref().map(|(_, used)| due(*used));
            next = [next, at].into_iter().flatten().min();
        }
        if released {
            self.device.release_completed();
        }
        [next, self.device.trim_uploads(now)]
            .into_iter()
            .flatten()
            .min()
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
        // The client's GPU may still be writing: wait on its explicit-sync
        // acquire fence (`wp_linux_drm_syncobj_v1`) if present, otherwise on
        // the dma-buf's implicit write fence.
        if import.image.is_some() {
            if let Some(fence) = buffer.take_acquire_fence() {
                frame.wait(fence)?;
            } else if let Some(plane) = buffer.dmabuf.planes.first()
                && let Ok(Some(fence)) = crystal_sys::gpu::read_fence(plane.fd.as_fd())
            {
                frame.wait(fence)?;
            }
        }
        let content = self.fresh_content();
        self.client_frames.insert(
            key,
            ClientFrame {
                buffer: address,
                history: history.clone(),
                seen: serial,
                content,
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
            .is_some_and(|(_, rebuilds, _)| *rebuilds == glass.rebuilds())
        {
            return Ok(());
        }
        let (pixels, width, height) = glass.small_pixels();
        let image = self.device.create_image(width, height, Format::Argb8888)?;
        frame.upload(&image, 0, 0, width, height, pixels, width as usize)?;
        let content = self.fresh_content();
        self.glass = Some((image, glass.rebuilds(), content));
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

    /// Fills the colour-conversion inputs of `push` for content described
    /// by `color`: its transfer and primaries, the output's SDR white, and
    /// (in `params`, whose first slot the caller sets to the flags) the
    /// content's peak and the output's headroom above SDR white.
    fn set_surface_color(&self, push: &mut Push, color: SurfaceColor) {
        let (white, headroom) = match &self.hdr {
            Some(hdr) => {
                let white = hdr.encoding.sdr_white_nits;
                let peak = hdr.encoding.peak_nits.unwrap_or(DEFAULT_PEAK_NITS);
                (white, (peak / white).max(1.0))
            }
            None => (SDR_WHITE_NITS, 1.0),
        };
        let (tf, tf_param) = match color.transfer {
            Transfer::Srgb => (0.0, 0.0),
            Transfer::Pq => (1.0, 0.0),
            Transfer::Linear => (2.0, 1.0),
            // Windows scRGB: 1.0 is 80 cd/m²; composition 1.0 is SDR white.
            Transfer::WindowsScrgb => (2.0, 80.0 / white),
            Transfer::Gamma22 => (3.0, 0.0),
            Transfer::Bt1886 => (4.0, 0.0),
            Transfer::Hlg => (5.0, 0.0),
            Transfer::Power(eexp) => (6.0, eexp as f32 / 10_000.0),
        };
        push.extra2 = [
            tf,
            match color.primaries {
                ColorPrimaries::Srgb => 0.0,
                ColorPrimaries::Bt2020 => 1.0,
                ColorPrimaries::DisplayP3 => 2.0,
                ColorPrimaries::DciP3 => 3.0,
                ColorPrimaries::AdobeRgb => 4.0,
            },
            white,
            tf_param,
        ];
        let peak_ratio = match color.transfer {
            // Absolute luminance transfers: 1.0 in composition is `white` cd/m².
            Transfer::Pq | Transfer::Hlg | Transfer::WindowsScrgb => color.max_nits as f32 / white,
            // Relative transfers: 1.0 is the surface's reference white (or
            // output SDR white when unspecified).
            _ => {
                let reference = if color.reference_nits > 0 {
                    color.reference_nits as f32
                } else {
                    white
                };
                color.max_nits as f32 / reference
            }
        }
        .max(1.0);
        push.params = [0.0, peak_ratio, headroom, 0.0];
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

    /// Records one draw. `content` identifies what the textures hold.
    fn draw(&mut self, pipe: Pipe, textures: &[&Image], push: &Push, content: u64) {
        let Some(frame) = self.frame.as_mut() else {
            return;
        };
        let pipeline = match (&self.hdr, pipe) {
            (None, Pipe::Solid) => &self.pipelines.solid,
            (None, Pipe::Texture) => &self.pipelines.texture,
            (None, Pipe::Opaque) => &self.pipelines.opaque,
            (None, Pipe::Wallpaper) => &self.pipelines.wallpaper,
            (None, Pipe::Glass) => &self.pipelines.glass,
            (Some(hdr), Pipe::Solid) => &hdr.pipelines.solid,
            (Some(hdr), Pipe::Texture) => &hdr.pipelines.texture,
            (Some(hdr), Pipe::Opaque) => &hdr.pipelines.opaque,
            (Some(hdr), Pipe::Wallpaper) => &hdr.pipelines.wallpaper,
            (Some(hdr), Pipe::Glass) => &hdr.pipelines.glass,
        };
        let bytes = push.bytes();
        frame.draw(pipeline, textures, &bytes);
        let quad = Rect {
            x: push.rect[0] as i32,
            y: push.rect[1] as i32,
            width: push.rect[2] as u32,
            height: push.rect[3] as u32,
        };
        let Some(area) = quad.intersect(self.clip) else {
            return;
        };
        let mut hash = mix(pipe as u64, content);
        for word in bytes.chunks_exact(8) {
            hash = mix(
                hash,
                u64::from_le_bytes(word.try_into().expect("eight bytes")),
            );
        }
        self.records.push(Record {
            area,
            replaces: matches!(pipe, Pipe::Opaque | Pipe::Wallpaper),
            hash,
        });
    }

    /// Replaces `rect` with `color`: a clear, which runs no shader.
    pub fn fill(&mut self, rect: Rect, color: u32) {
        if !self.visible(rect) {
            return;
        }
        if let Some(frame) = self.frame.as_mut() {
            frame.clear(rect.x, rect.y, rect.width, rect.height, color4(color));
        }
        if let Some(area) = rect.intersect(self.clip) {
            self.records.push(Record {
                area,
                replaces: true,
                hash: u64::from(color),
            });
        }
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
        let Some(thickness) = border else {
            self.draw(Pipe::Solid, &[], &push, 0);
            return;
        };
        // A border covers nothing farther than its thickness or corner
        // radius from the edge: draw four strips, not the whole rectangle.
        let reach = radii
            .top_left
            .max(radii.top_right)
            .max(radii.bottom_right)
            .max(radii.bottom_left)
            .max(thickness)
            .ceil() as u32
            + 1;
        for strip in edge_strips(rect, reach) {
            if strip.intersect(self.clip).is_some() {
                push.rect = rect4(strip);
                self.draw(Pipe::Solid, &[], &push, 0);
            }
        }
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
        self.draw(Pipe::Solid, &[], &push, 0);
    }

    /// Draws the wallpaper layer. Built-in procedural presets render directly
    /// on the GPU at native physical resolution (full float / FP16 in HDR,
    /// avoiding 8-bit banding and 1080p-to-4K upscaling); `Nebula` gets
    /// HDR starlight and shadow debanding on HDR outputs.
    pub fn wallpaper(
        &mut self,
        layer: &SurfaceLayer,
        preset: Option<crystal_config::WallpaperPreset>,
    ) {
        use crystal_config::WallpaperPreset;
        let rect = Rect {
            x: layer.x,
            y: layer.y,
            width: layer.width,
            height: layer.height,
        };
        if !self.visible(rect) {
            return;
        }
        let headroom = self.hdr.as_ref().map_or(1.0, |hdr| {
            let white = hdr.encoding.sdr_white_nits;
            let peak = hdr.encoding.peak_nits.unwrap_or(DEFAULT_PEAK_NITS);
            (peak / white).max(1.0)
        });
        if let Some(index) = preset.and_then(|preset| match preset {
            WallpaperPreset::Aurora => Some(0.0_f32),
            WallpaperPreset::Midnight => Some(1.0),
            WallpaperPreset::Dusk => Some(2.0),
            WallpaperPreset::Ember => Some(3.0),
            WallpaperPreset::Snow => Some(4.0),
            WallpaperPreset::Nebula => None,
        }) {
            let mut push = self.base(rect);
            push.params = [index, headroom, 0.0, 0.0];
            self.draw(Pipe::Wallpaper, &[], &push, 0);
            return;
        }
        let nebula_hdr = preset == Some(WallpaperPreset::Nebula) && self.hdr.is_some();
        if nebula_hdr {
            let buffer_limit = layer.buffer_dimensions();
            let key = (layer.client_id, layer.surface_id);
            let Some(surface) = self.surfaces.remove(&key) else {
                crate::paint::Painter::Gpu(self).missing(rect);
                return;
            };
            let scaled = layer.scale_buffer && buffer_limit != (rect.width, rect.height);
            self.draw_window_image(
                rect,
                (&surface.image, surface.content),
                (layer.argb, 0),
                buffer_limit,
                (0, 0),
                0,
                0,
                scaled,
                None,
                layer.alpha_multiplier,
                Some(headroom),
            );
            self.surfaces.insert(key, surface);
            return;
        }
        self.window(layer, layer.buffer_dimensions(), 0, 0);
    }

    pub fn window(
        &mut self,
        layer: &SurfaceLayer,
        buffer_limit: (u32, u32),
        radius: u32,
        fallback: u32,
    ) {
        self.window_at(layer, (0, 0), buffer_limit, radius, fallback);
    }

    pub fn window_at(
        &mut self,
        layer: &SurfaceLayer,
        shift: (i32, i32),
        buffer_limit: (u32, u32),
        radius: u32,
        fallback: u32,
    ) {
        let rect = Rect {
            x: layer.x + shift.0,
            y: layer.y + shift.1,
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
            let content = self
                .client_frames
                .get(&(layer.client_id, layer.surface_id))
                .map_or(0, |frame| frame.content);
            let scaled = layer.scale_buffer && buffer_limit != (rect.width, rect.height);
            self.draw_window_image(
                rect,
                (image, content),
                (
                    layer.argb,
                    layer.buffer_transform.sampling_flags(buffer.y_inverted),
                ),
                buffer_limit,
                offset,
                radius,
                fallback,
                scaled,
                layer.color.filter(|color| !color.is_srgb()),
                layer.alpha_multiplier,
                None,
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
        let scaled = layer.scale_buffer && buffer_limit != (rect.width, rect.height);
        self.draw_window_image(
            rect,
            (&surface.image, surface.content),
            (layer.argb, 0),
            buffer_limit,
            (0, 0),
            radius,
            fallback,
            scaled,
            layer.color.filter(|color| !color.is_srgb()),
            layer.alpha_multiplier,
            None,
        );
        self.surfaces.insert(key, surface);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "independent drawing inputs; a struct would be built only to be taken apart"
    )]
    fn draw_window_image(
        &mut self,
        rect: Rect,
        (image, content): (&Image, u64),
        (argb, turn): (bool, u32),
        buffer: (u32, u32),
        offset: (u32, u32),
        radius: u32,
        fallback: u32,
        scaled: bool,
        color: Option<SurfaceColor>,
        alpha_multiplier: u32,
        nebula_hdr_headroom: Option<f32>,
    ) {
        let mut push = self.base(rect);
        let radius = radius.min(rect.width / 2).min(rect.height / 2) as f32;
        let mut flags = if argb { 0 } else { 1 };
        if let Some(color) = color {
            flags |= 16;
            self.set_surface_color(&mut push, color);
        } else if let Some(headroom) = nebula_hdr_headroom {
            flags |= 512;
            push.params[2] = headroom;
        }
        if scaled {
            flags |= 4;
        }
        if radius > 0.0 {
            flags |= 8;
        }
        if alpha_multiplier != u32::MAX {
            flags |= 32;
            push.params[3] = (f64::from(alpha_multiplier) / f64::from(u32::MAX)) as f32;
        }
        // A turned dma-buf (see `BufferTransform::sampling_flags`).
        flags |= turn;
        push.radii = [0.0, 0.0, radius, radius];
        push.color = color4(fallback);
        push.params[0] = flags as f32;
        let (image_w, image_h) = if turn & 256 != 0 {
            (image.height(), image.width())
        } else {
            (image.width(), image.height())
        };
        let shown = (
            buffer.0.min(image_w.saturating_sub(offset.0)),
            buffer.1.min(image_h.saturating_sub(offset.1)),
        );
        push.extra = [
            shown.0 as f32,
            shown.1 as f32,
            offset.0 as f32,
            offset.1 as f32,
        ];
        // Opaque, square, full opacity, and no fallback colour inside the
        // quad: every pixel is replaced, so blending would only read the
        // target.
        let fills_quad = (flags & 4) != 0 || (shown.0 >= rect.width && shown.1 >= rect.height);
        if (flags & 1) != 0 && (flags & (8 | 32)) == 0 && fills_quad {
            self.draw(Pipe::Opaque, &[image], &push, content);
        } else {
            self.draw(Pipe::Texture, &[image], &push, content);
        }
    }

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
        let hit = self.pixel_textures.get(&key).is_some_and(|cached| {
            cached.source.strong_count() > 0
                && std::ptr::eq(cached.source.as_ptr(), Arc::as_ptr(pixels))
                && (cached.image.width(), cached.image.height()) == size
        });
        if !hit {
            self.pixel_textures.remove(&key);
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
                    let content = self.fresh_content();
                    self.pixel_textures.insert(
                        key,
                        PixelTexture {
                            image,
                            last_used: self.serial,
                            bytes: size.0 as usize * size.1 as usize * 4,
                            content,
                            source: Arc::downgrade(pixels),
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
        self.draw(Pipe::Texture, &[&cached.image], &push, cached.content);
        self.pixel_textures.insert(
            key,
            PixelTexture {
                last_used: self.serial,
                ..cached
            },
        );
    }

    /// Samples an imported client dma-buf directly into `rect`, scaled with
    /// all four corners rounded. Returns `false` if the dma-buf was not
    /// imported so the caller can fall back to a placeholder card.
    pub fn scaled_dmabuf(
        &mut self,
        rect: Rect,
        card: &crate::phone::CardDmabuf,
        radius: u32,
        backdrop: Option<u32>,
    ) -> bool {
        if !self.visible(rect) {
            return true;
        }
        let address = Arc::as_ptr(&card.buffer) as usize;
        let import = self
            .imports
            .remove(&address)
            .filter(|import| import.image.is_some());
        let Some(import) = import else {
            return false;
        };
        if let Some(color) = backdrop.filter(|_| card.argb) {
            self.rounded(rect, CornerRadii::uniform(radius as f32), color, None);
        }
        let image = import.image.as_ref().expect("filtered");
        let content = self
            .client_frames
            .get(&card.id)
            .map_or(0, |frame| frame.content);
        let mut push = self.base(rect);
        let radius = radius.min(rect.width / 2).min(rect.height / 2) as f32;
        let mut flags: u32 = 4 | u32::from(!card.argb);
        if radius > 0.0 {
            flags |= 8;
        }
        flags |= card.buffer_transform.sampling_flags(card.buffer.y_inverted);
        if let Some(color) = card.color.filter(|color| !color.is_srgb()) {
            flags |= 16;
            self.set_surface_color(&mut push, color);
        }
        push.radii = [radius; 4];
        push.params[0] = flags as f32;
        let (image_w, image_h) = card
            .buffer_transform
            .shown_size((image.width(), image.height()));
        let shown = (
            card.buffer_size
                .0
                .min(image_w.saturating_sub(card.source_offset.0)),
            card.buffer_size
                .1
                .min(image_h.saturating_sub(card.source_offset.1)),
        );
        push.extra = [
            shown.0 as f32,
            shown.1 as f32,
            card.source_offset.0 as f32,
            card.source_offset.1 as f32,
        ];
        self.draw(Pipe::Texture, &[image], &push, content);
        self.imports.insert(address, import);
        true
    }

    fn glass_push(&self, rect: Rect, mask: Mask<'_>) -> (Push, Option<(u64, u32)>) {
        let mut push = self.base(rect);
        match mask {
            Mask::Corners(radii) => push.radii = radii4(radii),
            Mask::Rounded { top, bottom } => {
                push.radii = [top as f32, top as f32, bottom as f32, bottom as f32];
            }
            Mask::Surface(layer) => {
                // A dma-buf's mask is read from its shown part, turned.
                let (turn, offset) = layer.dmabuf.as_ref().map_or((0, (0, 0)), |buffer| {
                    (
                        layer.buffer_transform.sampling_flags(buffer.y_inverted) >> 6,
                        layer.source_offset,
                    )
                });
                push.params[0] = 1.0 + turn as f32;
                push.extra = [
                    layer.x as f32,
                    layer.y as f32,
                    offset.0 as f32,
                    offset.1 as f32,
                ];
                return (push, Some((layer.client_id, layer.surface_id)));
            }
        }
        (push, None)
    }

    pub fn set_glass_side(&mut self, side: Option<crystal_renderer::Side>) {
        self.glass_side = side;
    }

    fn glass_side_flag(&self) -> f32 {
        match self.glass_side {
            Some(crystal_renderer::Side::Bright) => 1.0,
            Some(crystal_renderer::Side::Dim) => -1.0,
            None => 0.0,
        }
    }

    pub fn glass_from_cache(&mut self, rect: Rect, mask: Mask<'_>) {
        if !self.visible(rect) {
            return;
        }
        let Some((image, rebuilds, content)) = self.glass.take() else {
            return;
        };
        let (mut push, mask_surface) = self.glass_push(rect, mask);
        push.params[1] = 1.0;
        push.extra2 = [0.0, 0.0, 4.0, self.glass_side_flag()];
        self.draw_glass((&image, content), mask_surface, &push);
        self.glass = Some((image, rebuilds, content));
    }

    fn draw_glass(
        &mut self,
        (blurred, content): (&Image, u64),
        mask_surface: Option<(u64, u32)>,
        push: &Push,
    ) {
        match mask_surface {
            Some(key) => {
                if let Some(surface) = self.surfaces.remove(&key) {
                    let content = mix(content, surface.content);
                    self.draw(Pipe::Glass, &[blurred, &surface.image], push, content);
                    self.surfaces.insert(key, surface);
                    return;
                }
                // A dma-buf surface is not in `surfaces`: its mask is the
                // import its last frame waited for.
                let Some(&ClientFrame {
                    buffer,
                    content: mask_content,
                    ..
                }) = self.client_frames.get(&key)
                else {
                    return;
                };
                let Some(import) = self.imports.remove(&buffer) else {
                    return;
                };
                if let Some(image) = &import.image {
                    let content = mix(content, mask_content);
                    self.draw(Pipe::Glass, &[blurred, image], push, content);
                }
                self.imports.insert(buffer, import);
            }
            None => self.draw(Pipe::Glass, &[blurred], push, content),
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
        let box_radius = (radius / factor / 2).max(1);
        let backdrop = self
            .backdrop(region)
            .map(|backdrop| mix(mix(backdrop, u64::from(factor)), u64::from(box_radius)));
        let pair = match self.blur_pair(region, factor) {
            Ok(index) => index,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        // The same backdrop as when this region was last blurred: the
        // small images still hold the result.
        let reuse = backdrop.is_some() && self.blur[pair].backdrop == backdrop;
        if !reuse {
            if let Err(error) = self.ensure_blur_scratch(small) {
                self.error = Some(error);
                return;
            }
            self.blur[pair].backdrop = backdrop;
            self.run_blur(pair, region, factor, small, box_radius);
        }
        let (mut push, mask_surface) = self.glass_push(rect, mask);
        push.params[1] = SATURATION;
        // Only the top-left `small` of a reused, larger image is this blur.
        push.params[2] = small.0 as f32;
        push.params[3] = small.1 as f32;
        push.extra2 = [
            region.x as f32,
            region.y as f32,
            factor as f32,
            self.glass_side_flag(),
        ];
        // An unknown backdrop gets a content identity of its own, so glass
        // above it cannot be reused either.
        let content = match backdrop {
            Some(backdrop) => backdrop,
            None => self.fresh_content(),
        };
        let pair = self.blur.remove(pair);
        self.draw_glass((&pair.image, content), mask_surface, &push);
        self.blur.push(pair);
    }

    /// A signature of what this frame drew under `region` so far, when that
    /// alone decides its pixels: the clip covers the region and a draw
    /// that replaced all of it comes first.
    fn backdrop(&self, region: Rect) -> Option<u64> {
        if !contains(self.clip, region) {
            return None;
        }
        let start = self
            .records
            .iter()
            .rposition(|record| record.replaces && contains(record.area, region))?;
        let mut hash = rect_key(region);
        for record in &self.records[start..] {
            // What a draw does outside the region (where the clip allowed
            // it this frame) does not matter.
            if let Some(inside) = record.area.intersect(region) {
                hash = mix(mix(hash, record.hash), rect_key(inside));
            }
        }
        Some(hash)
    }

    /// Downsamples `region` of the target into the pair's first image and
    /// blurs it there with three box-pass pairs.
    fn run_blur(
        &mut self,
        pair: usize,
        region: Rect,
        factor: u32,
        small: (u32, u32),
        box_radius: u32,
    ) {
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
        let target = match &self.post {
            Some(post) => &post.compose.image,
            None => &self.targets[self.current].image,
        };
        let first = &self.blur[pair].image;
        let second = self.blur_scratch.as_ref().expect("ensured by the caller");
        // Down to the small image, straight from what is drawn so far. The
        // pair's image may be larger than `small` (a reused one).
        frame.render(first, (0, 0, small.0, small.1), None);
        let mut push = small_push;
        push.viewport = [first.width() as f32, first.height() as f32, 0.0, 0.0];
        push.params = [0.0, factor as f32, 0.0, 0.0];
        push.extra = [
            region.x as f32,
            region.y as f32,
            region.width as f32,
            region.height as f32,
        ];
        frame.draw(&self.pipelines.downsample, &[target], &push.bytes());
        for _ in 0..3 {
            for (source, destination, direction) in [(first, second, 0.0), (second, first, 1.0)] {
                frame.render(destination, (0, 0, small.0, small.1), None);
                let mut push = small_push;
                // Positions are relative to the whole destination image.
                push.viewport = [
                    destination.width() as f32,
                    destination.height() as f32,
                    0.0,
                    0.0,
                ];
                push.params = [0.0, box_radius as f32, direction, 0.0];
                push.extra = [small.0 as f32, small.1 as f32, 0.0, 0.0];
                frame.draw(&self.pipelines.blur, &[source], &push.bytes());
            }
        }
        frame.render(target, (0, 0, self.size.0, self.size.1), None);
        frame.scissor(clip.x, clip.y, clip.width, clip.height);
    }

    fn blur_pair(&mut self, region: Rect, factor: u32) -> io::Result<usize> {
        let serial = self.serial;
        if let Some(index) = self
            .blur
            .iter()
            .position(|pair| pair.region == region && pair.factor == factor)
        {
            self.blur[index].last_used = serial;
            return Ok(index);
        }
        let (width, height) = (
            region.width.div_ceil(factor),
            region.height.div_ceil(factor),
        );
        // Images are allocated with a little headroom, so a region growing
        // by a few pixels a frame (a resize drag) keeps its images.
        let allocated = (
            width.next_multiple_of(BLUR_GRANULE),
            height.next_multiple_of(BLUR_GRANULE),
        );
        // Glass that moved or was resized re-blurs into images it fits,
        // rather than create a pair every frame of a drag: the tightest
        // one at most twice what a new pair would take, so a shrunk region
        // does not keep a far larger image. Not a pair this frame already
        // drew from.
        let budget = 2 * u64::from(allocated.0) * u64::from(allocated.1);
        if let Some(index) = self
            .blur
            .iter()
            .enumerate()
            .filter(|(_, pair)| {
                let (w, h) = (pair.image.width(), pair.image.height());
                pair.factor == factor
                    && pair.last_used != serial
                    && w >= width
                    && h >= height
                    && u64::from(w) * u64::from(h) <= budget
            })
            .min_by_key(|(_, pair)| pair.image.width() * pair.image.height())
            .map(|(index, _)| index)
        {
            let pair = &mut self.blur[index];
            pair.region = region;
            pair.backdrop = None;
            pair.last_used = serial;
            return Ok(index);
        }
        // Bounded: a handful of live-glass regions per screen.
        if self.blur.len() >= 8
            && let Some(oldest) =
                (0..self.blur.len()).min_by_key(|&index| self.blur[index].last_used)
        {
            self.blur.remove(oldest);
        }
        let (width, height) = allocated;
        self.blur.push(BlurPair {
            region,
            factor,
            image: self.device.create_image(width, height, Format::Argb8888)?,
            last_used: serial,
            backdrop: None,
        });
        Ok(self.blur.len() - 1)
    }

    fn ensure_blur_scratch(&mut self, (width, height): (u32, u32)) -> io::Result<()> {
        let current = self
            .blur_scratch
            .as_ref()
            .map_or((0, 0), |image| (image.width(), image.height()));
        if current.0 < width || current.1 < height {
            let size = (current.0.max(width), current.1.max(height));
            self.blur_scratch = Some(self.device.create_image(size.0, size.1, Format::Argb8888)?);
        }
        Ok(())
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
                            // The key names what the patch shows.
                            content: key,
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
        self.draw(Pipe::Texture, &[&cached.image], &push, cached.content);
        self.patches.insert(key, cached);
    }
}

/// Packs a rectangle into one hash word.
fn rect_key(rect: Rect) -> u64 {
    (rect.x as u16 as u64)
        | (rect.y as u16 as u64) << 16
        | (rect.width as u16 as u64) << 32
        | (rect.height as u16 as u64) << 48
}

fn contains(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.width as i32 <= outer.x + outer.width as i32
        && inner.y + inner.height as i32 <= outer.y + outer.height as i32
}

/// The parts of `rect` within `reach` of its edges: the whole of it when
/// they would overlap.
fn edge_strips(rect: Rect, reach: u32) -> Vec<Rect> {
    if rect.width <= 2 * reach || rect.height <= 2 * reach {
        return vec![rect];
    }
    let inner_height = rect.height - 2 * reach;
    vec![
        Rect {
            height: reach,
            ..rect
        },
        Rect {
            y: rect.y + (rect.height - reach) as i32,
            height: reach,
            ..rect
        },
        Rect {
            y: rect.y + reach as i32,
            width: reach,
            height: inner_height,
            ..rect
        },
        Rect {
            x: rect.x + (rect.width - reach) as i32,
            y: rect.y + reach as i32,
            width: reach,
            height: inner_height,
        },
    ]
}

fn buffer_size(layer: &SurfaceLayer) -> (u32, u32) {
    layer.buffer_dimensions()
}

/// A backend that renders through the GPU into an offscreen target, for
/// tests and benchmarks. `present` waits until the GPU has finished.
pub struct OffscreenBackend {
    /// The primary head's renderer.
    pub gpu: GpuPainter,
    /// Every other head's (`--extra-head`).
    extra: Vec<GpuPainter>,
    /// Every head's name, the primary's first.
    names: Vec<String>,
    heads_changed: bool,
    /// The head the per-display methods address.
    current: usize,
    /// The target read back by [`Backend::framebuffer`] (captures only).
    readback: Vec<u32>,
    /// Time spent waiting for the GPU (not CPU work).
    pub waited: std::time::Duration,
    /// The last frame's wait, for `--frame-stats`.
    last_wait: std::time::Duration,
    /// Handed to clients like the DRM backend's, so a session here sees
    /// the same startup events as on a display.
    keymap: Option<crate::desktop::Keymap>,
}

impl OffscreenBackend {
    pub fn new(gpu: GpuPainter) -> Self {
        Self {
            gpu,
            extra: Vec::new(),
            names: vec!["Offscreen-0".into()],
            heads_changed: false,
            current: 0,
            readback: Vec::new(),
            waited: std::time::Duration::ZERO,
            last_wait: std::time::Duration::ZERO,
            keymap: crate::drm::builtin_keymap().ok(),
        }
    }

    /// Adds a display beyond the primary, drawn by `gpu`.
    pub fn add_head(&mut self, gpu: GpuPainter) {
        self.names.push(format!("Offscreen-{}", self.names.len()));
        self.extra.push(gpu);
    }

    fn painter_ref(&self) -> &GpuPainter {
        match self.current {
            0 => &self.gpu,
            head => &self.extra[head - 1],
        }
    }

    fn painter_mut(&mut self) -> &mut GpuPainter {
        match self.current {
            0 => &mut self.gpu,
            head => &mut self.extra[head - 1],
        }
    }
}

impl crate::desktop::Backend for OffscreenBackend {
    fn heads(&self) -> Vec<crate::outputs::HeadInfo> {
        std::iter::once(self.gpu.size())
            .chain(self.extra.iter().map(GpuPainter::size))
            .zip(&self.names)
            .map(|(size, name)| crate::outputs::HeadInfo::sized(name, size))
            .collect()
    }
    /// The first display and the chosen one trade places; an earlier
    /// choice is undone first.
    fn set_main_display(&mut self, name: Option<&str>) {
        let index = |names: &[String], wanted: &str| names.iter().position(|n| n == wanted);
        let main = name
            .filter(|name| index(&self.names, name).is_some())
            .unwrap_or("Offscreen-0")
            .to_owned();
        if self.names[0] == main {
            return;
        }
        for wanted in ["Offscreen-0", &main] {
            if let Some(index @ 1..) = index(&self.names, wanted) {
                std::mem::swap(&mut self.gpu, &mut self.extra[index - 1]);
                self.names.swap(0, index);
                self.heads_changed = true;
            }
        }
    }
    fn primary_name(&self) -> &str {
        &self.names[0]
    }
    fn take_heads_changed(&mut self) -> bool {
        std::mem::take(&mut self.heads_changed)
    }
    fn select_head(&mut self, head: usize) {
        self.current = head.min(self.extra.len());
    }
    fn size(&self) -> (u32, u32) {
        self.painter_ref().size()
    }
    fn resize(&mut self, _: u32, _: u32) -> io::Result<()> {
        Ok(())
    }
    /// Reads the target back, blocking: for captures, never per frame.
    fn framebuffer(&mut self) -> &mut [u32] {
        let mut readback = std::mem::take(&mut self.readback);
        if self
            .painter_ref()
            .read_scene_into(0, &mut readback)
            .is_err()
        {
            readback.clear();
        }
        self.readback = readback;
        &mut self.readback
    }
    fn painter(&mut self) -> crate::paint::Painter<'_> {
        crate::paint::Painter::Gpu(self.painter_mut())
    }
    fn has_uploaded_surface(&self, client: u64, surface: u32, history: &DamageHistory) -> bool {
        self.painter_ref().has_uploaded((client, surface), history)
    }
    fn can_patch_surface(&self, client: u64, surface: u32, pixels: &PatchedPixels) -> bool {
        self.painter_ref().can_patch((client, surface), pixels)
    }
    fn read_uploaded_surface(&mut self, client: u64, surface: u32) -> Option<Vec<u32>> {
        self.gpu.read_surface((client, surface))
    }
    fn trim_uploads(&mut self, now: std::time::Instant) -> Option<std::time::Instant> {
        self.gpu.trim(now)
    }
    fn present(&mut self, _: &[Rect], _: std::time::Duration) -> io::Result<()> {
        self.last_wait = std::time::Duration::ZERO;
        if let Some(fence) = self.painter_mut().finish()? {
            let started = std::time::Instant::now();
            let mut fds = [crystal_sys::poll::PollFd::readable(
                crystal_sys::fd::AsFd::as_fd(&fence),
            )];
            crystal_sys::poll::wait(&mut fds, None)?;
            self.last_wait = started.elapsed();
            self.waited += self.last_wait;
            self.painter_ref().device().release_completed();
        }
        Ok(())
    }
    fn gpu_time(&self) -> Option<std::time::Duration> {
        Some(self.last_wait)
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

/// Converts 10-bit PQ scan-out words (`XRGB2101010`, BT.2020) back to
/// gamma-2.2 `XRGB8888` with `sdr_white_nits` as white: for captures only.
fn decode_pq_pixels(pixels: &mut [u32], sdr_white_nits: f32) {
    use crystal_renderer::color::{Primaries, pq_to_nits};
    let to_srgb = Primaries::BT2020.conversion_to(&Primaries::SRGB);
    // 1024 entries per channel: the PQ curve is costly, the matrix is not.
    let nits: Vec<f64> = (0..1024)
        .map(|code| pq_to_nits(f64::from(code) / 1023.0) / f64::from(sdr_white_nits))
        .collect();
    for pixel in pixels {
        let channel = |shift: u32| nits[((*pixel >> shift) & 1023) as usize];
        let rgb = [channel(20), channel(10), channel(0)];
        let out = to_srgb.map(|row| {
            let value = (row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2]).clamp(0.0, 1.0);
            (value.powf(1.0 / 2.2) * 255.0).round() as u32
        });
        *pixel = 0xff00_0000 | (out[0] << 16) | (out[1] << 8) | out[2];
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
            patched: None,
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
            buffer_transform: crate::desktop::BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        }
    }

    fn scene(w: u32, h: u32, window_x: i32) -> Vec<SurfaceLayer> {
        scene_with_front(w, h, window_x, (260, 180))
    }

    /// [`scene`] with the front window, whose live glass covers it, of
    /// `size`.
    fn scene_with_front(w: u32, h: u32, window_x: i32, size: (u32, u32)) -> Vec<SurfaceLayer> {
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
            width: size.0,
            height: size.1,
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

    /// A stand-in for a client's GPU: renders pixels into an image it
    /// exported as a dma-buf. Scan-out images take no uploads (they have no
    /// `TRANSFER_DST` usage), so the pixels are drawn, as a client would.
    struct FakeClient(OffscreenBackend, DamageHistory);

    impl FakeClient {
        fn new(device: &Device, modifier: u64, (w, h): (u32, u32)) -> (Self, Dmabuf) {
            let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
            let dmabuf = gpu.add_scanout_target(Format::Argb8888, modifier).unwrap();
            (
                Self(OffscreenBackend::new(gpu), DamageHistory::default()),
                dmabuf,
            )
        }

        /// Draws opaque `pixels` over the whole image and waits for them.
        fn draw(&mut self, pixels: &[u32]) {
            let (w, h) = self.0.gpu.size();
            let whole = Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            };
            // New contents: the uploaded copy of the last ones is stale.
            self.1 = self.1.after(whole);
            self.0.gpu.invalidate_targets();
            let mut desktop = DesktopState::new(w, h);
            // No pointer over the client's own rendering.
            desktop.set_client_cursor(Some(crate::desktop::ClientCursor {
                pixels: Arc::from([0]),
                width: 1,
                height: 1,
                scale: 1,
                hotspot: (0, 0),
                generation: 1,
            }));
            let mut contents = layer(
                1,
                LayerKind::Wallpaper,
                whole,
                pixels.to_vec(),
                false,
                vec![],
            );
            contents.history = self.1.clone();
            desktop.set_layers(vec![contents]);
            desktop.render(&mut self.0).unwrap();
            // Reading the image back waits until the frame is drawn.
            assert_eq!(self.0.gpu.read_target(0).unwrap(), pixels);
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
        let (mut client, dmabuf) =
            FakeClient::new(&device, modifier, (window.width, window.height));
        let buffer = Arc::new(ClientBuffer::new(dmabuf));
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
            client.draw(&contents);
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

    /// A dma-buf drawn turned (each `set_buffer_transform`, with and
    /// without y-invert, whose first row is the bottom one) looks like the
    /// same pixels through SHM, which are turned on commit.
    #[test]
    fn turned_dmabufs_draw_like_shm() {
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
        let shown = (window.width, window.height);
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
        let upright: Vec<u32> = (0..window.width * window.height)
            .map(|i| {
                let (x, y) = (i % window.width, i / window.width);
                0xff00_0000 | (x & 255) << 16 | ((y * 2) & 255) << 8 | 0x40
            })
            .collect();
        for (value, y_inverted) in (0..8).flat_map(|value| [(value, false), (value, true)]) {
            let turn = crate::desktop::BufferTransform::new(value);
            let (raw_w, raw_h) = turn.shown_size(shown);
            // The client's buffer: the upright window turned back, and
            // stored bottom row first when y-inverted.
            let mut raw = vec![0; (raw_w * raw_h) as usize];
            for y in 0..shown.1 {
                for x in 0..shown.0 {
                    let (bx, by) = turn.buffer_pixel((x, y), shown);
                    let by = if y_inverted { raw_h - 1 - by } else { by };
                    raw[(by * raw_w + bx) as usize] = upright[(y * shown.0 + x) as usize];
                }
            }
            let (mut client, dmabuf) = FakeClient::new(&device, modifier, (raw_w, raw_h));
            client.draw(&raw);
            let buffer = Arc::new(ClientBuffer::new(dmabuf).y_inverted(y_inverted));
            let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
            gpu.add_offscreen_target().unwrap();
            let mut gpu_backend = OffscreenBackend::new(gpu);
            let mut software_backend = HeadlessBackend::new(w, h).unwrap();
            let mut on_gpu = DesktopState::new(w, h);
            let mut on_cpu = DesktopState::new(w, h);
            let shm = layer(
                4,
                LayerKind::Application,
                window,
                upright.clone(),
                true,
                vec![],
            );
            let mut shared = shm.clone();
            shared.pixels = Arc::from([]);
            shared.dmabuf = Some(Arc::clone(&buffer));
            shared.buffer_transform = turn;
            on_cpu.set_layers(vec![wallpaper.clone(), shm]);
            on_gpu.set_layers(vec![wallpaper.clone(), shared]);
            on_cpu.render(&mut software_backend).unwrap();
            on_gpu.render(&mut gpu_backend).unwrap();
            let (mean, far, _) = compare(
                software_backend.framebuffer(),
                &gpu_backend.gpu.read_target(0).unwrap(),
            );
            assert!(
                mean < 1.0,
                "transform {value}, y-inverted {y_inverted}: mean difference {mean}"
            );
            assert!(
                far < 0.005,
                "transform {value}, y-inverted {y_inverted}: {:.2}% far",
                far * 100.0
            );
        }
    }

    /// An idle window's pixels are packed away: the frames it is in stay the
    /// same, and so do those after it draws part of itself again.
    /// A window handed over as what changed looks as if it had been
    /// uploaded whole, also when some of its frames were never drawn.
    #[test]
    fn patched_windows_look_the_same() {
        use crate::inner::{HeldPixels, patched::tests::Client};
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (900, 700);
        let size = (780u32, 520u32);
        let frames = |patch: bool| {
            let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
            gpu.add_offscreen_target().unwrap();
            let mut backend = OffscreenBackend::new(gpu);
            let mut desktop = DesktopState::new(w, h);
            let mut layers = scene_with_front(w, h, 60, size);
            // Below the panel.
            let front = layers.len() - 2;
            let mut client = Client::new(size, 3);
            let mut held = HeldPixels::Whole(client.pixels.clone().into());
            let mut history = DamageHistory::default().after(client.full());
            layers[front].pixels = held.whole();
            layers[front].history = history.clone();
            let key = (layers[front].client_id, layers[front].surface_id);
            desktop.set_layers(layers.clone());
            desktop.render(&mut backend).unwrap();
            let mut shown = Vec::new();
            for step in 0..40 {
                let (patched, next) = client.commit(&held, &history, step % 4 != 3).unwrap();
                history = next;
                layers[front].history = history.clone();
                if patch {
                    layers[front].pixels = Arc::from([]);
                    layers[front].patched = Some(Arc::clone(&patched));
                } else {
                    layers[front].pixels = client.pixels.clone().into();
                }
                held = HeldPixels::Patched(Arc::clone(&patched));
                if step % 7 >= 5 {
                    continue;
                }
                if patch {
                    assert!(
                        backend.can_patch_surface(key.0, key.1, &patched),
                        "step {step}"
                    );
                }
                desktop.set_layers(layers.clone());
                desktop.render(&mut backend).unwrap();
                shown.push(backend.gpu.read_target(0).unwrap());
                let texture = backend.gpu.read_surface(key).unwrap();
                assert!(texture == client.pixels, "step {step}, patched {patch}");
            }
            // The second texture goes soon after the last step.
            let now = Instant::now();
            assert_eq!(backend.trim_uploads(now).is_some(), patch);
            assert_eq!(backend.trim_uploads(now + SCROLL_TEXTURE_LIFETIME), None);
            // A renderer that lost its texture asks for the window whole.
            backend.gpu.surfaces.clear();
            if let HeldPixels::Patched(patched) = &held {
                assert!(!backend.can_patch_surface(key.0, key.1, patched));
            }
            layers[front].x += 1;
            desktop.set_layers(layers);
            desktop.render(&mut backend).unwrap();
            assert!(backend.gpu.read_surface(key).unwrap() == client.pixels);
            shown
        };
        assert!(frames(true) == frames(false));
    }

    #[test]
    fn packed_windows_look_the_same() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (640, 400);
        let frames = |pack: bool| {
            let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
            gpu.add_offscreen_target().unwrap();
            let mut backend = OffscreenBackend::new(gpu);
            let mut desktop = DesktopState::new(w, h);
            let mut layers = scene(w, h, 200);
            let full = |layer: &SurfaceLayer| Rect {
                x: 0,
                y: 0,
                width: layer.width,
                height: layer.height,
            };
            for layer in &mut layers {
                layer.history = DamageHistory::default().after(full(layer));
            }
            let front = layers.len() - 1;
            let whole = Arc::clone(&layers[front].pixels);
            let mut shown = Vec::new();
            let mut render = |layers: &[SurfaceLayer]| {
                desktop.set_layers(layers.to_vec());
                desktop.render(&mut backend).unwrap();
                shown.push(backend.gpu.read_target(0).unwrap());
                let window = &layers[front];
                backend.has_uploaded_surface(window.client_id, 1, &window.history)
            };
            assert!(render(&layers), "the GPU has the window");
            if pack {
                layers[front].pixels = Arc::from([]);
            }
            assert!(render(&layers));
            layers[front].x += 40;
            assert!(render(&layers), "moved while packed");
            // It draws again: whole pixels, a little damage.
            let mut pixels = whole.to_vec();
            pixels[..20].fill(0xff00_ff00);
            layers[front].pixels = pixels.into();
            layers[front].history = layers[front].history.after(Rect {
                x: 0,
                y: 0,
                width: 20,
                height: 1,
            });
            assert!(render(&layers));
            shown
        };
        assert!(frames(true) == frames(false));
    }

    /// A dma-buf window shown in the switcher or overview is sampled live on
    /// the GPU even when it is not in the active workspace's layers.
    #[test]
    fn switcher_draws_live_dmabuf_thumbnails() {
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
        let (mut client, dmabuf) = FakeClient::new(&device, modifier, (160, 100));
        let mut upload = |color: u32| client.draw(&vec![color; 160 * 100]);
        let buffer = Arc::new(ClientBuffer::new(dmabuf));
        let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let mut gpu_backend = OffscreenBackend::new(gpu);
        let mut desktop = DesktopState::new(w, h);
        desktop.set_blur_enabled(false);
        // Only the wallpaper is in layers (the window is on another workspace).
        desktop.set_layers(vec![SurfaceLayer {
            patched: None,
            client_id: 1,
            surface_id: 1,
            x: 0,
            y: 0,
            width: w,
            height: h,
            pixels: vec![0xff10_141c; (w * h) as usize].into(),
            kind: LayerKind::Wallpaper,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: crate::desktop::BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        }]);
        let mut history = DamageHistory::default();
        for color in [0xff20_cc40u32, 0xff20_40ccu32] {
            upload(color);
            history = history.after(Rect {
                x: 0,
                y: 0,
                width: 160,
                height: 100,
            });
            desktop.set_switcher(Some(crate::phone::SwitcherScene {
                cards: vec![crate::phone::SceneCard {
                    rect: Rect {
                        x: 80,
                        y: 70,
                        width: 160,
                        height: 100,
                    },
                    size: (160, 100),
                    pixels: Arc::from(Vec::new()),
                    dmabuf: Some(crate::phone::CardDmabuf {
                        id: (9, 1),
                        buffer: Arc::clone(&buffer),
                        buffer_size: (160, 100),
                        source_offset: (0, 0),
                        buffer_transform: crate::desktop::BufferTransform::NORMAL,
                        argb: false,
                        color: None,
                        history: history.clone(),
                    }),
                    app_id: "crystal.onyx".into(),
                    name: "Onyx".into(),
                    ring: false,
                    plate: false,
                }],
                texts: Vec::new(),
                workspaces: Vec::new(),
                search: None,
                band: None,
            }));
            assert!(desktop.render(&mut gpu_backend).unwrap());
            let pixels = gpu_backend.gpu.read_target(0).unwrap();
            // Sample inside the card away from the centred default cursor.
            let sample = pixels[95 * w as usize + 110];
            assert_eq!(sample & 0x00ff_ffff, color & 0x00ff_ffff);
        }
    }

    /// HDR output shows the desktop as SDR would: the frame decoded from
    /// its 10-bit PQ target matches the software renderer, on a full frame
    /// and on a partial one.
    #[test]
    fn hdr_output_encodes_the_desktop_as_pq() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (480, 320);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target_in(Format::Xrgb2101010).unwrap();
        gpu.set_hdr(
            Some(HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: Some(600.0),
                gains: [1.0; 3],
            }),
            Format::Xrgb2101010,
        )
        .unwrap();
        assert!(gpu.hdr_active());
        let mut gpu_backend = OffscreenBackend::new(gpu);
        let mut software_backend = HeadlessBackend::new(w, h).unwrap();
        let mut on_gpu = DesktopState::new(w, h);
        let mut on_cpu = DesktopState::new(w, h);
        for window_x in [100, 140] {
            on_cpu.set_layers(scene(w, h, window_x));
            on_gpu.set_layers(scene(w, h, window_x));
            on_cpu.render(&mut software_backend).unwrap();
            on_gpu.render(&mut gpu_backend).unwrap();
            let (mean, far, worst) = compare(
                software_backend.framebuffer(),
                &gpu_backend.gpu.read_target(0).unwrap(),
            );
            eprintln!(
                "window at {window_x}: mean {mean:.3}, {:.3}% far, worst {worst}",
                far * 100.0
            );
            assert!(mean < 1.5, "mean difference {mean}");
            assert!(far < 0.01, "{:.2}% far", far * 100.0);
        }
        // Night Light in HDR warms the encoded frame via Bradford LMS
        // chromatic adaptation, not the composed buffer.
        gpu_backend
            .gpu
            .set_hdr(
                Some(HdrEncoding {
                    sdr_white_nits: 203.0,
                    peak_nits: Some(600.0),
                    gains: crystal_renderer::color::white_balance_lms(4000).map(|gain| gain as f32),
                }),
                Format::Xrgb2101010,
            )
            .unwrap();
        on_gpu.set_layers(scene(w, h, 140));
        on_gpu.render(&mut gpu_backend).unwrap();
        let warm = gpu_backend.gpu.read_target(0).unwrap();
        let neutral = software_backend.framebuffer();
        let blue = |pixels: &[u32]| pixels.iter().map(|p| u64::from(p & 0xff)).sum::<u64>();
        let red = |pixels: &[u32]| {
            pixels
                .iter()
                .map(|p| u64::from((p >> 16) & 0xff))
                .sum::<u64>()
        };
        assert!(blue(&warm) * 10 < blue(neutral) * 9, "blue is reduced");
        assert!(red(&warm) * 100 > red(neutral) * 97, "red is kept");
    }

    /// The magnifier and colour filter on the GPU match the software
    /// renderer's, when they turn on, pan, meet new damage, and turn off,
    /// and captures read the plain frame.
    /// Two targets alternate, so each frame also catches up on the last.
    fn views_match_the_software_reference(hdr: bool) {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (480, 320);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        for _ in 0..2 {
            if hdr {
                gpu.add_offscreen_target_in(Format::Xrgb2101010).unwrap();
            } else {
                gpu.add_offscreen_target().unwrap();
            }
        }
        if hdr {
            let encoding = HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: None,
                gains: [1.0; 3],
            };
            gpu.set_hdr(Some(encoding), Format::Xrgb2101010).unwrap();
        }
        let mut gpu_backend = OffscreenBackend::new(gpu);
        let mut software_backend = HeadlessBackend::new(w, h).unwrap();
        let mut on_gpu = DesktopState::new(w, h);
        let mut on_cpu = DesktopState::new(w, h);
        let mut target = 0;
        let mut frame = |window_x: i32, pointer: (f64, f64), mode: &str, filter: ColorFilter| {
            let mut config = crystal_config::Config::default();
            config.preferences.insert("magnifier".into(), mode.into());
            for desktop in [&mut on_cpu, &mut on_gpu] {
                desktop.set_layers(scene(w, h, window_x));
                desktop.update_magnifier(|m| m.configure(&config));
                desktop.set_color_filter(filter);
                desktop.handle_input(crate::desktop::InputEvent::PointerMotion {
                    x: pointer.0,
                    y: pointer.1,
                });
            }
            target = 1 - target;
            gpu_backend.gpu.select_target(target);
            assert!(on_cpu.render(&mut software_backend).unwrap());
            assert!(on_gpu.render(&mut gpu_backend).unwrap());
            let close = |software: &[u32], gpu: &[u32], what: &str| {
                let (mean, far, worst) = compare(software, gpu);
                eprintln!(
                    "{what} {mode} {filter:?}: mean {mean:.3}, {:.3}% far, worst {worst}",
                    far * 100.0
                );
                assert!(mean < 1.5, "{what} {mode} {filter:?}: mean {mean}");
                assert!(far < 0.015, "{what} {mode} {filter:?}: {far} far");
            };
            close(
                software_backend.framebuffer(),
                &gpu_backend.gpu.read_target(target).unwrap(),
                "screen",
            );
            close(
                on_cpu.captured(&mut software_backend),
                &gpu_backend.gpu.read_scene(target).unwrap(),
                "capture",
            );
        };
        frame(100, (200.0, 100.0), "Off", ColorFilter::Off);
        frame(100, (200.0, 100.0), "Full screen", ColorFilter::Off);
        frame(100, (300.0, 250.0), "Full screen", ColorFilter::Off);
        frame(140, (300.0, 250.0), "Full screen", ColorFilter::Off);
        frame(140, (300.0, 250.0), "Lens", ColorFilter::Off);
        frame(140, (20.0, 250.0), "Lens", ColorFilter::Off);
        frame(120, (90.0, 60.0), "Lens", ColorFilter::Inverted);
        frame(120, (90.0, 60.0), "Off", ColorFilter::Greyscale);
        frame(100, (90.0, 60.0), "Off", ColorFilter::Deuteranopia);
        frame(100, (90.0, 60.0), "Off", ColorFilter::Off);
        frame(140, (90.0, 60.0), "Off", ColorFilter::Off);
    }

    #[test]
    fn magnifier_and_filters_match_the_software_reference() {
        views_match_the_software_reference(false);
        views_match_the_software_reference(true);
    }

    /// A PQ surface on an SDR output: reference white maps to white,
    /// darker levels follow sRGB, and highlights above it compress.
    #[test]
    fn pq_surfaces_are_converted_on_sdr_outputs() {
        use crate::desktop::{ColorPrimaries, SurfaceColor, Transfer};
        use crystal_renderer::color::linear_to_srgb;
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (4, 1);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let grey = |code: u32| 0xff00_0000 | (code << 16) | (code << 8) | code;
        // 8-bit PQ (SMPTE ST 2084) codes of 50, 100, 203, and 4000 cd/m².
        let pixels = [112, 130, 148, 230].map(grey);
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let mut window = layer(
            1,
            LayerKind::Wallpaper,
            full,
            pixels.to_vec(),
            false,
            vec![],
        );
        window.color = Some(SurfaceColor {
            transfer: Transfer::Pq,
            primaries: ColorPrimaries::Srgb,
            max_nits: 4000,
            reference_nits: 0,
        });
        let glass = GlassCache::default();
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        let out = gpu.read_target(0).unwrap();
        let channel = |index: usize| out[index] & 0xff;
        let expect = |nits: f64| (linear_to_srgb(nits / 203.0) * 255.0).round() as i64;
        for (index, nits) in [(0, 50.0), (1, 100.0)] {
            let got = i64::from(channel(index));
            assert!(
                (got - expect(nits)).abs() <= 6,
                "{nits} cd/m² became {got}, expected about {}",
                expect(nits)
            );
        }
        assert!(channel(2) >= 230, "reference white stays near white");
        assert!(
            channel(3) >= channel(2),
            "highlights are not darker than white"
        );
    }

    /// HLG, Windows scRGB, and pure power-curve surfaces convert accurately
    /// into the composition space.
    #[test]
    fn hlg_scrgb_and_power_surfaces_convert_on_gpu() {
        use crate::desktop::{ColorPrimaries, SurfaceColor, Transfer};
        use crystal_renderer::color::linear_to_srgb;
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (3, 1);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let grey = |code: u32| 0xff00_0000 | (code << 16) | (code << 8) | code;
        let glass = GlassCache::default();

        // HLG: 0.75 (~191/255) is BT.2408 reference white (203 cd/m² -> ~255).
        let hlg_pixels = [0, 128, 191].map(grey);
        let mut window = layer(
            1,
            LayerKind::Wallpaper,
            full,
            hlg_pixels.to_vec(),
            false,
            vec![],
        );
        window.color = Some(SurfaceColor {
            transfer: Transfer::Hlg,
            primaries: ColorPrimaries::Srgb,
            max_nits: 1000,
            reference_nits: 0,
        });
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        let out = gpu.read_target(0).unwrap();
        assert_eq!(out[0] & 0xff, 0, "HLG black stays black");
        assert!(
            (out[2] & 0xff) >= 230,
            "HLG 0.75 reference white maps near white, got {}",
            out[2] & 0xff
        );

        // Windows scRGB: 1.0 (80 cd/m²) maps to 80 / 203 linear (~0.394 -> sRGB ~169).
        let scrgb_pixels = [0, 128, 255].map(grey);
        let mut window = layer(
            2,
            LayerKind::Wallpaper,
            full,
            scrgb_pixels.to_vec(),
            false,
            vec![],
        );
        window.color = Some(SurfaceColor {
            transfer: Transfer::WindowsScrgb,
            primaries: ColorPrimaries::Srgb,
            max_nits: 1000,
            reference_nits: 80,
        });
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        let out = gpu.read_target(0).unwrap();
        let expected_80 = (linear_to_srgb(80.0 / 203.0) * 255.0).round() as i64;
        let got_80 = i64::from(out[2] & 0xff);
        assert!(
            (got_80 - expected_80).abs() <= 6,
            "Windows scRGB 1.0 (80 nits) became {got_80}, expected ~{expected_80}"
        );

        // Power curve gamma 2.2: 0.5^2.2 = 0.2176 -> sRGB ~128.
        let power_pixels = [0, 128, 255].map(grey);
        let mut window = layer(
            3,
            LayerKind::Wallpaper,
            full,
            power_pixels.to_vec(),
            false,
            vec![],
        );
        window.color = Some(SurfaceColor {
            transfer: Transfer::Power(22_000),
            primaries: ColorPrimaries::Srgb,
            max_nits: 0,
            reference_nits: 0,
        });
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        let out = gpu.read_target(0).unwrap();
        let expected_mid = (linear_to_srgb((128.0_f64 / 255.0).powf(2.2)) * 255.0).round() as i64;
        let got_mid = i64::from(out[1] & 0xff);
        assert!(
            (got_mid - expected_mid).abs() <= 6,
            "power 2.2 midtone became {got_mid}, expected ~{expected_mid}"
        );
    }

    /// Pure BT.2020 primaries up to the display's HDR peak must not be crushed
    /// by BT.709 out-of-gamut overshoot during tone mapping, and Night Light
    /// must not desaturate pure BT.2020 primaries into non-zero other channels.
    #[test]
    fn hdr_bt2020_primaries_and_night_light_are_not_crushed() {
        use crate::desktop::{ColorPrimaries, SurfaceColor, Transfer};
        use crystal_renderer::color::pq_to_nits;
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        // Pixel 0: pure black; Pixel 1: pure BT.2020 red at ~486 nits
        // (8-bit PQ code 172 -> ~491 nits; clamped cleanly to 486-nit peak);
        // Pixel 2: SDR white (203 nits, 8-bit PQ code 148).
        let (w, h) = (3, 1);
        let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
        gpu.add_offscreen_target_in(Format::Xrgb2101010).unwrap();
        gpu.set_hdr(
            Some(HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: Some(486.0),
                gains: [1.0, 1.0, 1.0],
            }),
            Format::Xrgb2101010,
        )
        .unwrap();
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let pq_486: u32 = 172;
        let pq_203: u32 = 148;
        let pixels = vec![
            0xff00_0000,
            0xff00_0000 | (pq_486 << 16),
            0xff00_0000 | (pq_203 << 16) | (pq_203 << 8) | pq_203,
        ];
        let mut window = layer(1, LayerKind::Application, full, pixels, false, vec![]);
        window.color = Some(SurfaceColor {
            transfer: Transfer::Pq,
            primaries: ColorPrimaries::Bt2020,
            max_nits: 486,
            reference_nits: 203,
        });
        let glass = GlassCache::default();
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        // Read raw 10-bit XRGB2101010 PQ words directly.
        let raw = device.read_pixels(&gpu.targets[0].image).unwrap();
        let unpack = |word: u32| ((word >> 20) & 1023, (word >> 10) & 1023, word & 1023);
        let (r0, g0, b0) = unpack(raw[0]);
        assert_eq!((r0, g0, b0), (0, 0, 0), "PQ black must stay exact 0");
        let (r1, g1, b1) = unpack(raw[1]);
        let r1_nits = pq_to_nits(f64::from(r1) / 1023.0);
        let g1_nits = pq_to_nits(f64::from(g1) / 1023.0);
        let b1_nits = pq_to_nits(f64::from(b1) / 1023.0);
        assert!(
            (r1_nits - 486.0).abs() <= 25.0,
            "pure BT.2020 red at 486 nits was crushed to {r1_nits:.1} nits (raw=({r1},{g1},{b1}))"
        );
        // FP16 round-trip through extended gamma 2.2 leaves at most ~0.03 nits
        // (~0.006% of peak) of cross-channel rounding noise.
        assert!(
            g1_nits < 0.1 && b1_nits < 0.1,
            "pure BT.2020 red leaked into G/B: G={g1_nits:.3} B={b1_nits:.3} nits (raw=({r1},{g1},{b1}))"
        );

        // Now turn Night Light on at maximum warmth (2000 K) via Bradford LMS:
        // black stays 0, pure BT.2020 red keeps zero blue leak, and white adapts
        // to the true 2000 K BT.2020 white point (~[1.0, 0.43, 0.065] relative)
        // instead of the over-reddened sRGB-in-BT.2020 distortion.
        gpu.set_hdr(
            Some(HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: Some(486.0),
                gains: crystal_renderer::color::white_balance_lms(2000).map(|gain| gain as f32),
            }),
            Format::Xrgb2101010,
        )
        .unwrap();
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        let raw = device.read_pixels(&gpu.targets[0].image).unwrap();
        assert_eq!(
            unpack(raw[0]),
            (0, 0, 0),
            "PQ black stays 0 under Night Light"
        );
        let (_, _, b1) = unpack(raw[1]);
        assert!(
            b1 <= 4,
            "Night Light leaked blue into pure BT.2020 red: {b1}"
        );
        let (rw, gw, bw) = unpack(raw[2]);
        let [rn, gn, bn] = [rw, gw, bw].map(|code| pq_to_nits(f64::from(code) / 1023.0));
        assert!(
            (gn / rn - 0.43).abs() < 0.04 && (bn / rn - 0.065).abs() < 0.02,
            "2000K HDR white ratio off: R={rn:.1} G={gn:.1} B={bn:.1} (G/R={:.3}, B/R={:.3})",
            gn / rn,
            bn / rn
        );
    }

    /// Undescribed SDR content encoded for HDR must follow pure gamma 2.2
    /// (matching physical SDR monitors), not the piecewise sRGB linear toe
    /// that lifts dark shadows 2x-4x and makes SDR UI look washed out.
    #[test]
    fn sdr_shadows_in_hdr_follow_gamma22_not_piecewise_srgb() {
        use crystal_renderer::color::pq_to_nits;
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let codes: [u32; 5] = [0, 10, 20, 40, 255];
        let (w, h) = (codes.len() as u32, 1);
        let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
        gpu.add_offscreen_target_in(Format::Xrgb2101010).unwrap();
        gpu.set_hdr(
            Some(HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: Some(486.0),
                gains: [1.0; 3],
            }),
            Format::Xrgb2101010,
        )
        .unwrap();
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let pixels: Vec<u32> = codes
            .iter()
            .map(|&v| 0xff00_0000 | (v << 16) | (v << 8) | v)
            .collect();
        let window = layer(1, LayerKind::Application, full, pixels, false, vec![]);
        let glass = GlassCache::default();
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (w, h), 0, 0);
        gpu.finish().unwrap();
        let raw = device.read_pixels(&gpu.targets[0].image).unwrap();
        for (idx, &code) in codes.iter().enumerate() {
            let pq_r = (raw[idx] >> 20) & 1023;
            let got_nits = pq_to_nits(f64::from(pq_r) / 1023.0);
            let expected_nits = (f64::from(code) / 255.0).powf(2.2) * 203.0;
            let tol = (expected_nits * 0.08).max(0.08);
            assert!(
                (got_nits - expected_nits).abs() <= tol,
                "SDR code {code}/255 encoded to {got_nits:.3} nits, expected gamma-2.2 {expected_nits:.3} nits"
            );
        }
    }

    /// Native GPU procedural wallpapers render directly into FP16 HDR with
    /// smooth 10-bit PQ ramps (no 8-bit contour banding), Display-P3 richness,
    /// and bounded HDR core radiance.
    #[test]
    fn hdr_procedural_wallpapers_render_smoothly_without_banding_or_clipping() {
        use crystal_config::WallpaperPreset;
        use crystal_renderer::color::pq_to_nits;
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (512, 72);
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
        gpu.add_offscreen_target_in(Format::Xrgb2101010).unwrap();
        gpu.set_hdr(
            Some(HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: Some(486.0),
                gains: [1.0; 3],
            }),
            Format::Xrgb2101010,
        )
        .unwrap();
        let wall = layer(
            1,
            LayerKind::Wallpaper,
            full,
            vec![0xff00_0000; (w * h) as usize],
            false,
            vec![],
        );
        let glass = GlassCache::default();
        let unpack = |word: u32| ((word >> 20) & 1023, (word >> 10) & 1023, word & 1023);

        for preset in [
            WallpaperPreset::Aurora,
            WallpaperPreset::Midnight,
            WallpaperPreset::Dusk,
            WallpaperPreset::Ember,
            WallpaperPreset::Snow,
        ] {
            gpu.prepare(vec![full], std::slice::from_ref(&wall), &glass, &[])
                .unwrap();
            gpu.set_clip(full);
            gpu.wallpaper(&wall, Some(preset));
            gpu.finish().unwrap();
            let raw = device.read_pixels(&gpu.targets[0].image).unwrap();
            let mut min_ch = f64::MAX;
            let mut max_ch = 0.0_f64;
            for &word in &raw {
                let (r, g, b) = unpack(word);
                for code in [r, g, b] {
                    let nits = pq_to_nits(f64::from(code) / 1023.0);
                    min_ch = min_ch.min(nits);
                    max_ch = max_ch.max(nits);
                }
            }
            assert!(
                max_ch <= 495.0,
                "{preset:?} exceeded display peak: {max_ch:.1} nits"
            );
            if preset == WallpaperPreset::Ember {
                assert!(
                    min_ch < 2.0,
                    "Ember shadows should stay deep: {min_ch:.2} nits"
                );
                assert!(
                    max_ch > 90.0,
                    "Ember HDR core should glow well above its 54-nit SDR cap: {max_ch:.1} nits"
                );
                // Adjacent pixels along a dark row must step smoothly (no 8-bit
                // 6-7 PQ-step banding jumps).
                let row = &raw[..w as usize];
                let max_step = row
                    .windows(2)
                    .map(|pair| {
                        let (r0, g0, b0) = unpack(pair[0]);
                        let (r1, g1, b1) = unpack(pair[1]);
                        r0.abs_diff(r1).max(g0.abs_diff(g1)).max(b0.abs_diff(b1))
                    })
                    .max()
                    .unwrap_or(0);
                assert!(
                    max_step <= 4,
                    "Ember dark row had banding step of {max_step} PQ codes"
                );
            }
        }
    }

    /// The built-in Nebula wallpaper in HDR keeps deep space near 0 nits while
    /// lifting bright star pinpoints cleanly above SDR white into HDR headroom.
    #[test]
    fn nebula_hdr_wallpaper_keeps_space_dark_and_lifts_stars_into_hdr() {
        use crystal_config::WallpaperPreset;
        use crystal_renderer::color::pq_to_nits;
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (8, 8);
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
        gpu.add_offscreen_target_in(Format::Xrgb2101010).unwrap();
        gpu.set_hdr(
            Some(HdrEncoding {
                sdr_white_nits: 203.0,
                peak_nits: Some(486.0),
                gains: [1.0; 3],
            }),
            Format::Xrgb2101010,
        )
        .unwrap();
        // Mostly pure space black, with a bright white star at (4, 4).
        let mut pixels = vec![0xff00_0000_u32; (w * h) as usize];
        pixels[(4 * w + 4) as usize] = 0xffff_ffff;
        let wall = layer(1, LayerKind::Wallpaper, full, pixels, false, vec![]);
        let glass = GlassCache::default();
        gpu.prepare(vec![full], std::slice::from_ref(&wall), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.wallpaper(&wall, Some(WallpaperPreset::Nebula));
        gpu.finish().unwrap();
        let raw = device.read_pixels(&gpu.targets[0].image).unwrap();
        let unpack = |word: u32| ((word >> 20) & 1023, (word >> 10) & 1023, word & 1023);
        let (sr, sg, sb) = unpack(raw[0]);
        let space_nits = pq_to_nits(f64::from(sr.max(sg).max(sb)) / 1023.0);
        assert!(
            space_nits < 0.5,
            "Nebula space background should stay black: {space_nits:.3} nits"
        );
        let (tr, tg, tb) = unpack(raw[(4 * w + 4) as usize]);
        let star_nits = pq_to_nits(f64::from(tr.min(tg).min(tb)) / 1023.0);
        assert!(
            star_nits > 280.0 && star_nits <= 495.0,
            "Nebula star should sparkle above 203-nit SDR white within 486-nit peak: {star_nits:.1} nits"
        );
    }

    /// A scaled surface with a cropped source window (`wp_viewport.set_source`)
    /// must sample only inside `[offset, offset + shown]` and never bleed
    /// padding pixels from outside the crop.
    #[test]
    fn scaled_surface_respects_source_crop_window() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (8, 8);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        // Top-left 4×4 is pure green; the rest of the 8×8 buffer is magenta padding.
        let mut pixels = vec![0xffff_00ff; (w * h) as usize];
        for y in 0..4 {
            for x in 0..4 {
                pixels[(y * w + x) as usize] = 0xff00_ff00;
            }
        }
        let mut window = layer(1, LayerKind::Application, full, pixels, false, vec![]);
        window.scale_buffer = true;
        let glass = GlassCache::default();
        gpu.prepare(vec![full], std::slice::from_ref(&window), &glass, &[])
            .unwrap();
        gpu.set_clip(full);
        gpu.window(&window, (4, 4), 0, 0);
        gpu.finish().unwrap();
        let out = gpu.read_target(0).unwrap();
        for (idx, &px) in out.iter().enumerate() {
            assert_eq!(
                px, 0xff00_ff00,
                "pixel {idx} bled padding outside source crop: {px:#010x}"
            );
        }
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
            gpu.prepare(vec![clip], std::slice::from_ref(window), &glass, &[])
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

    /// Typing into a window over another one leaves the backdrop of its
    /// live glass as it was: the blur is reused, and the frame is the same
    /// as one blurred from scratch. Moving or resizing the window blurs
    /// again, reusing its images without edge bleed.
    #[test]
    fn live_glass_reuses_backdrop_and_blur_images() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (480, 360);
        let open = || {
            let mut gpu = GpuPainter::new(device.clone(), w, h).unwrap();
            gpu.add_offscreen_target().unwrap();
            let mut desktop = DesktopState::new(w, h);
            desktop.set_blur_radius(28);
            (OffscreenBackend::new(gpu), desktop)
        };
        let (mut warm, mut warm_desktop) = open();
        let mut layers = scene(w, h, 150);
        warm_desktop.set_layers(layers.clone());
        warm_desktop.render(&mut warm).unwrap();
        let backdrops = |backend: &OffscreenBackend| {
            backend
                .gpu
                .blur
                .iter()
                .map(|pair| pair.backdrop)
                .collect::<Vec<_>>()
        };
        let images = |backend: &OffscreenBackend| {
            backend
                .gpu
                .blur
                .iter()
                .map(|pair| (pair.image.width(), pair.image.height()))
                .collect::<Vec<_>>()
        };
        let before = backdrops(&warm);
        let before_images = images(&warm);
        assert!(before.iter().any(Option::is_some), "no live glass to reuse");
        // New text in the front window only.
        let front = &mut layers[3];
        let mut pixels = front.pixels.to_vec();
        pixels[20 * front.width as usize + 30] = 0xffff_ffff;
        front.pixels = pixels.into();
        front.history = front.history.after(Rect {
            x: 30,
            y: 20,
            width: 1,
            height: 1,
        });
        warm_desktop.set_layers(layers.clone());
        warm_desktop.render(&mut warm).unwrap();
        assert_eq!(backdrops(&warm), before, "the blur was not reused");
        let (mut cold, mut cold_desktop) = open();
        cold_desktop.set_layers(layers.clone());
        cold_desktop.render(&mut cold).unwrap();
        assert_eq!(
            warm.gpu.read_target(0).unwrap(),
            cold.gpu.read_target(0).unwrap(),
            "a reused blur differs from a fresh one"
        );
        // Moving the window moves what lies under its glass: it blurs
        // again, into the pair it had (same size), and draws as a fresh
        // blur does.
        layers[3].x += 8;
        warm_desktop.set_layers(layers.clone());
        warm_desktop.render(&mut warm).unwrap();
        assert_ne!(backdrops(&warm), before);
        assert_eq!(warm.gpu.blur.len(), before.len(), "moving made a new pair");
        let (mut cold, mut cold_desktop) = open();
        cold_desktop.set_layers(layers);
        cold_desktop.render(&mut cold).unwrap();
        assert_eq!(
            warm.gpu.read_target(0).unwrap(),
            cold.gpu.read_target(0).unwrap(),
            "a moved blur differs from a fresh one"
        );
        // Shrunk, then grown by a few pixels: the same images each time,
        // without edge bleed.
        for size in [(236, 164), (244, 170)] {
            let layers = scene_with_front(w, h, 150, size);
            warm_desktop.set_layers(layers.clone());
            warm_desktop.render(&mut warm).unwrap();
            assert_eq!(images(&warm), before_images, "{size:?} made a new pair");
            let (mut cold, mut cold_desktop) = open();
            cold_desktop.set_layers(layers);
            cold_desktop.render(&mut cold).unwrap();
            assert_eq!(
                warm.gpu.read_target(0).unwrap(),
                cold.gpu.read_target(0).unwrap(),
                "{size:?}: a reused blur differs from a fresh one"
            );
        }
    }

    /// Fills are clears, which ignore the scissor: they must still keep to
    /// the clip.
    #[test]
    fn fills_stay_inside_the_clip() {
        let device = match Device::open(None, false) {
            Ok(device) => device,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let (w, h) = (32, 32);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        gpu.clear_to_black().unwrap();
        let clip = Rect {
            x: 4,
            y: 6,
            width: 10,
            height: 8,
        };
        gpu.prepare(vec![clip], &[], &GlassCache::default(), &[])
            .unwrap();
        gpu.set_clip(clip);
        gpu.fill(
            Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            0x8040_2010,
        );
        gpu.finish().unwrap();
        let pixels = gpu.read_target(0).unwrap();
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let inside = (4..14).contains(&x) && (6..14).contains(&y);
                let expected = if inside { 0x8040_2010 } else { 0xff00_0000 };
                assert_eq!(
                    pixels[(y as u32 * w + x as u32) as usize],
                    expected,
                    "({x}, {y})"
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
                .read_pixels(&device.import_dmabuf_readable(&dmabuf.borrow()).unwrap())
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
        let local_glslc =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tools/bin/glslc");
        let glslc = if local_glslc.is_file() {
            local_glslc
        } else {
            std::path::PathBuf::from("glslc")
        };
        let output =
            std::env::temp_dir().join(format!("crystal-shader-check-{}", std::process::id()));
        for shader in [
            "quad.vert",
            "solid.frag",
            "texture.frag",
            "glass.frag",
            "downsample.frag",
            "blur.frag",
            "encode.frag",
            "wallpaper.frag",
        ] {
            let status = std::process::Command::new(&glslc)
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

/// Frame costs of typical 1080p scenes on the GPU, for before/after
/// comparisons: `cargo test --release -p crystal-comp bench_frames --
/// --ignored --nocapture`. GPU times follow the GPU clock, which the driver
/// changes freely; compare runs made back to back.
#[cfg(test)]
mod bench {
    use super::*;
    use crate::desktop::{DecorationMetadata, DesktopState, InputEvent, LayerKind};
    use crystal_renderer::{GlassKind, GlassRegion};

    fn layer(id: u64, kind: LayerKind, rect: Rect, color: u32, glass: bool) -> SurfaceLayer {
        SurfaceLayer {
            patched: None,
            client_id: id,
            surface_id: 1,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            pixels: vec![color; (rect.width * rect.height) as usize].into(),
            kind,
            argb: kind != LayerKind::Wallpaper,
            decoration: (kind == LayerKind::Application).then(|| DecorationMetadata {
                title: format!("Window {id}"),
                app_id: "crystal-onyx".into(),
                focused: id == 4,
                buffer_size: Some((rect.width, rect.height)),
                ..DecorationMetadata::default()
            }),
            glass_regions: if glass {
                vec![GlassRegion {
                    rect: Rect { x: 0, y: 0, ..rect },
                    radius: 0,
                    kind: GlassKind::Onyx,
                }]
                .into()
            } else {
                Vec::new().into()
            },
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: crate::desktop::BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_frames() {
        let device = Device::open(None, false).unwrap();
        let (w, h) = (1920u32, 1080u32);
        let mut gpu = GpuPainter::new(device, w, h).unwrap();
        gpu.add_offscreen_target().unwrap();
        let mut backend = OffscreenBackend::new(gpu);
        let mut desktop = DesktopState::new(w, h);
        desktop.set_blur_radius(28);
        let wallpaper: Vec<u32> = (0..w * h)
            .map(|i| 0xff00_0000 | ((i % w) * 255 / w) << 16 | ((i / w) * 255 / h) << 8)
            .collect();
        let mut wall = layer(
            1,
            LayerKind::Wallpaper,
            Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            0,
            false,
        );
        wall.pixels = wallpaper.into();
        let back = layer(
            3,
            LayerKind::Application,
            Rect {
                x: 100,
                y: 100,
                width: 900,
                height: 650,
            },
            0x6020_3040,
            true,
        );
        let front = layer(
            4,
            LayerKind::Application,
            Rect {
                x: 700,
                y: 300,
                width: 900,
                height: 600,
            },
            0x5010_1010,
            true,
        );
        let panel = layer(
            5,
            LayerKind::Panel,
            Rect {
                x: 0,
                y: h as i32 - 48,
                width: w,
                height: 48,
            },
            0x4010_1018,
            false,
        );
        let layers = |x: i32| {
            vec![
                wall.clone(),
                back.clone(),
                SurfaceLayer { x, ..front.clone() },
                panel.clone(),
            ]
        };
        let measure =
            |label: &str,
             desktop: &mut DesktopState,
             backend: &mut OffscreenBackend,
             step: &mut dyn FnMut(&mut DesktopState, &mut OffscreenBackend, u32)| {
                let mut gpu_total = 0.0;
                let mut cpu_total = 0.0;
                let n = 40;
                for i in 0..n + 5 {
                    step(desktop, backend, i);
                    let started = std::time::Instant::now();
                    desktop.render(backend).unwrap();
                    let all = started.elapsed().as_secs_f64() * 1000.0;
                    let gpu = backend.last_wait.as_secs_f64() * 1000.0;
                    if i >= 5 {
                        gpu_total += gpu;
                        cpu_total += all - gpu;
                    }
                }
                eprintln!(
                    "{label}: gpu {:.3} ms, cpu {:.3} ms",
                    gpu_total / n as f64,
                    cpu_total / n as f64
                );
            };
        desktop.set_layers(layers(700));
        desktop.render(&mut backend).unwrap();
        measure("full redraw", &mut desktop, &mut backend, &mut |d, b, i| {
            b.gpu.targets.iter_mut().for_each(|t| t.fresh = true);
            d.handle_input(InputEvent::PointerMotion {
                x: 10.0 + f64::from(i % 2),
                y: 10.0,
            });
        });
        measure(
            "pointer over glass",
            &mut desktop,
            &mut backend,
            &mut |d, _, i| {
                d.handle_input(InputEvent::PointerMotion {
                    x: 500.0 + f64::from(i * 3),
                    y: 400.0,
                });
            },
        );
        measure("window drag", &mut desktop, &mut backend, &mut |d, _, i| {
            d.set_layers(layers(700 + (i as i32 % 20) * 4));
        });
        let mut typed = SurfaceLayer {
            x: 700,
            ..front.clone()
        };
        measure(
            "typing in live-glass window",
            &mut desktop,
            &mut backend,
            &mut |d, _, i| {
                let line = Rect {
                    x: 20 + (i as i32 % 40) * 9,
                    y: 200,
                    width: 9,
                    height: 18,
                };
                typed.history = typed.history.after(line);
                typed.pixels = typed.pixels.to_vec().into();
                d.set_layers(vec![
                    wall.clone(),
                    back.clone(),
                    typed.clone(),
                    panel.clone(),
                ]);
            },
        );
        desktop.set_blur_radius(0);
        measure(
            "full redraw no blur",
            &mut desktop,
            &mut backend,
            &mut |d, b, i| {
                b.gpu.targets.iter_mut().for_each(|t| t.fresh = true);
                d.handle_input(InputEvent::PointerMotion {
                    x: 10.0 + f64::from(i % 2),
                    y: 10.0,
                });
            },
        );
    }
}
