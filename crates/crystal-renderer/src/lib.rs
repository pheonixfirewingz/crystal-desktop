//! Deterministic premultiplied-ARGB software rendering.

pub mod bidi;
mod blend;
mod blur_cache;
mod bmp;
mod canvas;
pub mod color;
mod color_glyph;
mod coverage;
mod decoration;
mod font;
mod glass;
mod image;
mod jpeg;
mod path;
mod picture;
mod rect;
mod shape;
pub mod shaper;
mod theme;
pub use bidi::{BaseDirection, BidiInfo, VisualRun};
pub(crate) use blend::{
    Divider, LANES, bilinear_mix, bilinear_sample, interpolate_argb, lerp_pixel, lerp_row, mix,
    over_span, scale_argb, with_row_scratch,
};
pub use blend::{over, rgba};
pub use blur_cache::BlurCache;
pub(crate) use blur_cache::HARD_BLUR_CACHE_ENTRIES;
pub use bmp::decode_bmp;
pub use canvas::{Axis, Canvas};
pub(crate) use coverage::{CornerMask, full_span, rounded_coverage};
pub use decoration::{DecorationControl, DecorationLayout, WindowState};
pub use font::{
    FontBytes, FontFace, FontMeasure, FontMetrics, GLYPH_CACHE_BUDGET, PositionedGlyph,
    SoftwareFont, TextRun, default_fallback_font_paths, default_font_path, default_mono_font_path,
};
pub use glass::{
    DEFAULT_BLUR_RADIUS, DEFAULT_SATURATION, GLASS_SHADOW_BLUR, GLASS_SHADOW_OFFSET,
    GLASS_SHADOW_SPREAD, GlassCache, GlassColors, GlassKind, GlassMask, GlassRegion,
    MAX_GLASS_REGIONS,
};
pub use image::{
    ArgbImage, Frame, decode_png, decode_png_frames, decode_png_limited, downscale_argb_box,
    encode_png, frame_delay, open_png, scale_argb_contain, scale_argb_cover, scale_pixels,
};
pub use jpeg::{JpegImage, decode_jpeg};
pub use path::{
    AlphaMask, CornerRadii, FLATTEN_TOLERANCE, InnerStroke, Path, PathFiller, Transform2D,
};
pub use picture::{Orientation, Picture, PictureFormat, Placement, decode_picture};
pub use rect::Rect;
pub use shape::icon;
pub use shaper::Script;
pub use theme::{
    ACCENT_PRESETS, AccentPreset, GlassElevation, SIDE_HYSTERESIS, SIDE_THRESHOLD, Side,
    THEME_FLAG_CUSTOM_ACCENT, THEME_FLAG_GLASS, THEME_SCALE, Theme, ThemeWire, Tokens,
    middle_factor, pick_side, rgb_luma,
};
