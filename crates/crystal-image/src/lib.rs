//! Crystal's picture files: recognising a format, decoding it to
//! premultiplied ARGB, and writing PNG. Every part of the desktop that
//! reads a picture (wallpapers, Opal, thumbnails, the login screen) goes
//! through here, so a format added here works everywhere.
//!
//! Every decoder is Crystal's own, written from the specifications listed
//! in `references/image/README.md`.
//!
//! Files are untrusted. Every decoder takes a pixel limit, checks it before
//! allocating, and returns an error (never panics) on malformed data.

mod bmp;
mod deflate;
mod gif;
mod ico;
mod jpeg;
mod jxl;
mod netpbm;
mod picture;
mod png;
mod qoi;
mod svg;
mod tiff;
mod webp;

pub use ico::{decode_icon, decode_icon_resource};
pub use jpeg::{JpegImage, decode_jpeg_reduced, jpeg_size};
pub use picture::{
    Orientation, Picture, PictureFormat, decode_picture, decode_picture_to_cover, picture_size,
};
pub use png::{decode_png, encode_png, open_png};
pub use svg::{decode_svg, svg_size};

/// Premultiplied ARGB pixels (`0xAARRGGBB`), row by row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgbImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

/// One frame of an animation, already composited, and how long it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub image: ArgbImage,
    pub delay: std::time::Duration,
}

/// A frame delay in milliseconds as browsers show it: 10 ms or less
/// (often written as "as fast as possible") plays at 100 ms.
pub fn frame_delay(milliseconds: u64) -> std::time::Duration {
    std::time::Duration::from_millis(if milliseconds <= 10 {
        100
    } else {
        milliseconds
    })
}

/// Straight-alpha 8-bit samples as premultiplied ARGB.
pub fn premultiply(red: u8, green: u8, blue: u8, alpha: u8) -> u32 {
    let alpha_u32 = u32::from(alpha);
    let scale = |channel: u8| (u32::from(channel) * alpha_u32 + 127) / 255;
    alpha_u32 << 24 | scale(red) << 16 | scale(green) << 8 | scale(blue)
}

/// `src` over `dst`, both premultiplied (Porter-Duff source-over).
fn over(src: u32, dst: u32) -> u32 {
    let inverse = 255 - (src >> 24);
    let scale = |shift: u32| (((dst >> shift) & 0xff) * inverse + 127) / 255;
    // A premultiplied channel never exceeds its alpha, so no sum passes 255.
    src + (scale(24) << 24 | scale(16) << 16 | scale(8) << 8 | scale(0))
}
