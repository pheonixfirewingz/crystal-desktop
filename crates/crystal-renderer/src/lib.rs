//! Deterministic premultiplied-ARGB software rendering.

mod bidi;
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
mod grapheme;
mod hash;
mod image;
mod jpeg;
pub use jpeg::{JpegImage, decode_jpeg_reduced, jpeg_size};
mod damage;
mod lru;
pub mod motion;
mod path;
mod picture;
mod pixels;
mod rect;
mod scrolled;
mod shape;
mod shaper;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_font;
mod theme;
mod vector;
mod wallpaper;
pub use bidi::BaseDirection;
pub(crate) use blend::{
    Divider, LANES, ROUND, bilinear_mix, bilinear_sample, interpolate_argb, lerp_pixel, lerp_row,
    mix, over_color, over_row, over_span, round_byte, scale_argb, with_row_scratch,
};
pub use blend::{over, rgba};
pub use blur_cache::BlurCache;
pub(crate) use blur_cache::HARD_BLUR_CACHE_ENTRIES;
pub use canvas::{Canvas, RoundCorners};
pub(crate) use coverage::{CornerMask, full_span, rounded_coverage};
pub use damage::DamageList;
pub use decoration::{DecorationControl, DecorationLayout, WindowState};
pub use font::{
    FontBytes, FontFace, FontMeasure, FontMetrics, PositionedGlyph, SoftwareFont, TextRun,
    default_font_path,
};
pub use glass::{
    GLASS_SHADOW_BLUR, GLASS_SHADOW_OFFSET, GlassCache, GlassColors, GlassKind, GlassMask,
    GlassRegion, MAX_GLASS_REGIONS,
};
pub use grapheme::{grapheme_boundaries, prev_grapheme_boundary};
pub use hash::{FastHash, FastHasher};
pub use image::{
    ArgbImage, Frame, decode_png, downscale_argb_box, encode_png, frame_delay, open_png,
    scale_argb_contain, scale_argb_cover, scale_pixels,
};
pub use lru::Lru;
pub use path::{AlphaMask, CornerRadii, InnerStroke, Path, PathFiller, Transform2D};
pub use picture::{
    Orientation, Picture, PictureFormat, Placement, decode_picture, decode_picture_to_cover,
    picture_size,
};
pub use rect::Rect;
pub use scrolled::{MAX_SCROLLED_PIECES, ScrolledPixels};
pub use shape::icon;
pub use theme::{
    ACCENT_PRESETS, AccentPreset, GlassElevation, Side, Theme, ThemeWire, Tokens, pick_side,
    rgb_luma,
};
pub use wallpaper::ProceduralWallpaper;
