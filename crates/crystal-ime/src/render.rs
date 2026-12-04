//! Draws the popup with Crystal's widgets. The font engine loads with the
//! first popup; the surface state and its pixels exist only while a popup
//! shows. Nothing animates.

use crate::ui::Msg;
use crystal_renderer::{GlassRegion, Tokens};
use crystal_ui::SurfaceState;
use crystal_ui::anim::MotionPolicy;
use crystal_ui::client::SurfaceId;
use crystal_ui::event::PointerButton;
use crystal_ui::geom::{Point, Scale};
use crystal_ui::icon::IconCache;
use crystal_ui::text::{TextEngine, TextStyle};
use crystal_ui::tree::Node;
use std::io;
use std::time::Instant;

pub struct Renderer {
    text: Option<TextEngine>,
    icons: IconCache,
    tokens: Tokens,
    scale: Scale,
    surface: Option<SurfaceState<Msg>>,
}

/// One drawn frame, borrowed from the renderer.
pub struct Frame<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u32],
    pub glass: &'a [GlassRegion],
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            text: None,
            icons: IconCache::new(),
            tokens: Tokens::default(),
            scale: Scale::ONE,
            surface: None,
        }
    }

    fn text(&mut self) -> io::Result<&mut TextEngine> {
        if self.text.is_none() {
            self.text = Some(TextEngine::open_default()?);
        }
        Ok(self.text.as_mut().expect("loaded above"))
    }

    /// The logical width of `text` in `style`.
    pub fn measure(&mut self, text: &str, style: TextStyle) -> f32 {
        self.text()
            .map(|engine| {
                engine
                    .layout_text(text, style, None, Scale::ONE)
                    .logical_size()
                    .width
            })
            .unwrap_or(text.chars().count() as f32 * style.size)
    }

    pub fn set_tokens(&mut self, tokens: Tokens) {
        self.tokens = tokens;
        if let Some(surface) = self.surface.as_mut() {
            surface.apply_tokens(tokens);
        }
    }

    pub fn set_scale(&mut self, scale_120: u32) {
        self.scale = Scale::from_scale_120(scale_120.max(120));
    }

    /// Frees the surface's pixels (the popup closed).
    pub fn clear(&mut self) {
        self.surface = None;
    }

    /// Draws `node` at `logical` size.
    pub fn render(&mut self, node: Node<Msg>, logical: (u32, u32)) -> io::Result<Frame<'_>> {
        let scale = self.scale;
        let physical = (
            scale.to_physical_ceil_u32(logical.0 as f32).max(1),
            scale.to_physical_ceil_u32(logical.1 as f32).max(1),
        );
        let fresh = self
            .surface
            .as_ref()
            .is_none_or(|s| s.viewport_px != physical || s.scale != scale);
        if fresh {
            let mut surface = SurfaceState::new(SurfaceId(1), physical.0, physical.1, scale, true);
            surface.motion_policy = MotionPolicy {
                animations: false,
                ..MotionPolicy::default()
            };
            surface.configure(physical.0, physical.1, scale);
            surface.apply_tokens(self.tokens);
            self.surface = Some(surface);
        }
        self.text()?;
        let Self {
            text,
            icons,
            surface,
            ..
        } = self;
        let (Some(text), Some(surface)) = (text.as_mut(), surface.as_mut()) else {
            return Err(io::Error::other("no surface"));
        };
        surface.reconcile(node);
        let frame = surface.render(text, icons, Instant::now());
        Ok(Frame {
            width: frame.width,
            height: frame.height,
            pixels: surface.pixels(),
            glass: surface.glass_regions(),
        })
    }

    pub fn pointer_motion(&mut self, x: f32, y: f32) -> Vec<Msg> {
        self.surface.as_mut().map_or_else(Vec::new, |surface| {
            surface
                .input
                .pointer_motion(&mut surface.tree, Point::new(x, y))
        })
    }

    pub fn pointer_button(&mut self, pressed: bool) -> Vec<Msg> {
        self.surface.as_mut().map_or_else(Vec::new, |surface| {
            surface.input.pointer_button(
                &mut surface.tree,
                PointerButton::Left,
                pressed,
                Instant::now(),
            )
        })
    }

    pub fn pointer_leave(&mut self) -> Vec<Msg> {
        self.surface.as_mut().map_or_else(Vec::new, |surface| {
            surface.input.pointer_leave(&mut surface.tree)
        })
    }

    /// Whether hover or press changed what the surface shows.
    pub fn needs_redraw(&self) -> bool {
        self.surface
            .as_ref()
            .is_some_and(SurfaceState::has_pending_work)
    }
}
