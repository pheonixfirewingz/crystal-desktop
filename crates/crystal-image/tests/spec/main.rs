//! Specification tests of the picture decoders.
//!
//! These tests hold the decoders to the format specifications, not to what the
//! decoders happen to return. Expected pictures come from one of:
//!
//! * a stream assembled in the test, with the section it follows cited, whose
//!   picture is known because the test chose it;
//! * a fixture in `tests/data`, made by `tests/data/generate.py` and decoded
//!   there by a different decoder (the reference decoder printed in RFC 6386,
//!   libwebp, libjpeg-turbo, libtiff, libjxl, Pillow).
//!
//! The streams assembled here can be written out and decoded by Pillow as
//! well, which guards the tests against their own mistakes; see
//! `tests/data/crosscheck.py`.
//!
//! A test changes only when the specification says it is wrong.

mod api;
mod bmp;
mod common;
mod deflate;
mod edges;
mod fax;
mod gif;
mod ico;
mod jpeg;
mod jpeg_kinds;
mod jxl;
mod netpbm;
mod png_apng;
mod qoi;
mod robustness;
mod svg;
mod svg_effects;
mod svg_structure;
mod svg_text;
mod tiff;
mod vp8l_writer;
mod webp_alpha;
mod webp_animation;
mod webp_container;
mod webp_lossless;
mod webp_lossy;
