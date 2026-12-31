use std::io::{self, BufRead, Seek};

const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgbImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

pub fn decode_png<R: BufRead + Seek>(reader: R) -> io::Result<ArgbImage> {
    decode_png_limited(reader, MAX_DECODED_BYTES)
}

/// [`decode_png`] with a caller-chosen limit on decoded bytes (4 per pixel).
pub fn decode_png_limited<R: BufRead + Seek>(
    reader: R,
    max_decoded_bytes: usize,
) -> io::Result<ArgbImage> {
    let limits = png::Limits {
        bytes: max_decoded_bytes,
    };
    let mut decoder = png::Decoder::new_with_limits(reader, limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(png_error)?;
    if reader.info().animation_control.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "animated PNG is not supported",
        ));
    }
    let output_size = reader.output_buffer_size().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "PNG output size is unavailable")
    })?;
    if output_size == 0 || output_size > max_decoded_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG exceeds Crystal's decoded image limit",
        ));
    }
    let mut bytes = vec![0; output_size];
    let output = reader.next_frame(&mut bytes).map_err(png_error)?;
    let pixel_count = (output.width as usize)
        .checked_mul(output.height as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PNG dimensions overflow"))?;
    if pixel_count == 0 || pixel_count > max_decoded_bytes / 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG dimensions exceed Crystal's image limit",
        ));
    }
    let pixels = png_pixels(&bytes[..output.buffer_size()], output.color_type)?;
    if pixels.len() != pixel_count {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG frame has an inconsistent byte count",
        ));
    }
    Ok(ArgbImage {
        width: output.width,
        height: output.height,
        pixels,
    })
}

/// 8-bit PNG samples (after `normalize_to_color8`) as premultiplied ARGB.
pub(crate) fn png_pixels(bytes: &[u8], color_type: png::ColorType) -> io::Result<Vec<u32>> {
    let opaque =
        |r: u8, g: u8, b: u8| 0xff00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
    Ok(match color_type {
        png::ColorType::Rgba => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| premultiply(p[0], p[1], p[2], p[3]))
            .collect(),
        png::ColorType::Rgb => bytes
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| opaque(p[0], p[1], p[2]))
            .collect(),
        png::ColorType::GrayscaleAlpha => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| premultiply(p[0], p[0], p[0], p[1]))
            .collect(),
        png::ColorType::Grayscale => bytes.iter().map(|&g| opaque(g, g, g)).collect(),
        png::ColorType::Indexed => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PNG palette was not expanded",
            ));
        }
    })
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

/// Decoded frames and loop count from a PNG or APNG.
pub(crate) struct DecodedPngFrames {
    pub(crate) frames: Vec<Frame>,
    /// Number of plays (`0` means loop forever).
    pub(crate) loops: u32,
}

/// Decodes a PNG and, for an animated PNG (APNG), every frame composited
/// over the previous ones, with the number of plays (0: forever). The
/// frames together may hold at most `max_pixels`; a longer animation comes
/// back as its first frame alone.
pub(crate) fn decode_png_frames(data: &[u8], max_pixels: usize) -> io::Result<DecodedPngFrames> {
    let invalid = |message: &'static str| io::Error::new(io::ErrorKind::InvalidData, message);
    // The decoder's own buffers: one frame, plus room for small pictures.
    let limits = png::Limits {
        bytes: max_pixels.saturating_mul(4).max(1 << 20),
    };
    let mut decoder = png::Decoder::new_with_limits(io::Cursor::new(data), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(png_error)?;
    let Some(animation) = reader.info().animation_control else {
        let image = decode_png_limited(io::Cursor::new(data), max_pixels.saturating_mul(4))?;
        return Ok(DecodedPngFrames {
            frames: vec![Frame {
                image,
                delay: std::time::Duration::ZERO,
            }],
            loops: 0,
        });
    };
    let (width, height) = reader.info().size();
    let (w, h) = (width as usize, height as usize);
    if w.saturating_mul(h) == 0 || w.saturating_mul(h) > max_pixels {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "PNG is larger than Crystal's image limit",
        ));
    }
    let default_is_frame = reader.info().frame_control.is_some();
    let total = animation.num_frames as usize + usize::from(!default_is_frame);
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| invalid("PNG output size is unavailable"))?;
    let mut buffer = vec![0u8; size];
    let mut canvas = vec![0u32; w * h];
    let mut frames: Vec<Frame> = Vec::new();
    let mut default_image = None;
    let mut budget = max_pixels;
    for index in 0..total {
        let output = match reader.next_frame(&mut buffer) {
            Ok(output) => output,
            // A damaged later frame ends the animation early.
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(png_error(error)),
        };
        let pixels = png_pixels(&buffer[..output.buffer_size()], output.color_type)?;
        let Some(control) = reader.info().frame_control else {
            // The default image, shown by viewers without APNG support.
            default_image = Some(ArgbImage {
                width: output.width,
                height: output.height,
                pixels,
            });
            continue;
        };
        let (fx, fy) = (control.x_offset as usize, control.y_offset as usize);
        let (fw, fh) = (output.width as usize, output.height as usize);
        if fx + fw > w || fy + fh > h || pixels.len() != fw * fh {
            return Err(invalid("APNG frame lies outside the picture"));
        }
        let dispose = if index == usize::from(!default_is_frame)
            && control.dispose_op == png::DisposeOp::Previous
        {
            png::DisposeOp::Background
        } else {
            control.dispose_op
        };
        let saved: Option<Vec<u32>> = (dispose == png::DisposeOp::Previous).then(|| {
            (0..fh)
                .flat_map(|row| canvas[(fy + row) * w + fx..(fy + row) * w + fx + fw].to_vec())
                .collect()
        });
        for row in 0..fh {
            let line = &mut canvas[(fy + row) * w + fx..(fy + row) * w + fx + fw];
            let source = &pixels[row * fw..(row + 1) * fw];
            match control.blend_op {
                png::BlendOp::Source => line.copy_from_slice(source),
                png::BlendOp::Over => {
                    for (dst, &src) in line.iter_mut().zip(source) {
                        *dst = crate::over(src, *dst);
                    }
                }
            }
        }
        if budget < w * h {
            // Too long to keep in memory: show the first frame only.
            frames.truncate(1);
            return Ok(DecodedPngFrames { frames, loops: 0 });
        }
        budget -= w * h;
        let denominator = if control.delay_den == 0 {
            100
        } else {
            u64::from(control.delay_den)
        };
        frames.push(Frame {
            image: ArgbImage {
                width,
                height,
                pixels: canvas.clone(),
            },
            delay: frame_delay(u64::from(control.delay_num) * 1000 / denominator),
        });
        match dispose {
            png::DisposeOp::None => {}
            png::DisposeOp::Background => {
                for row in 0..fh {
                    canvas[(fy + row) * w + fx..(fy + row) * w + fx + fw].fill(0);
                }
            }
            png::DisposeOp::Previous => {
                if let Some(saved) = saved {
                    for row in 0..fh {
                        canvas[(fy + row) * w + fx..(fy + row) * w + fx + fw]
                            .copy_from_slice(&saved[row * fw..(row + 1) * fw]);
                    }
                }
            }
        }
    }
    if frames.is_empty() {
        let image = default_image.ok_or_else(|| invalid("APNG has no frames"))?;
        return Ok(DecodedPngFrames {
            frames: vec![Frame {
                image,
                delay: std::time::Duration::ZERO,
            }],
            loops: 0,
        });
    }
    Ok(DecodedPngFrames {
        frames,
        loops: animation.num_plays,
    })
}

pub fn open_png(path: &std::path::Path) -> io::Result<ArgbImage> {
    decode_png(std::io::BufReader::new(std::fs::File::open(path)?))
}

/// Encodes premultiplied ARGB pixels (`0xAARRGGBB`) as a PNG: RGB when every
/// pixel is opaque, which is smaller and quicker, else straight-alpha RGBA.
pub fn encode_png(width: u32, height: u32, pixels: &[u32]) -> io::Result<Vec<u8>> {
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "PNG dimensions overflow"))?;
    if width == 0 || height == 0 || pixels.len() != count {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PNG pixel buffer does not match dimensions",
        ));
    }
    let invalid = |error| io::Error::new(io::ErrorKind::InvalidData, error);
    let opaque = pixels.iter().all(|pixel| pixel >> 24 == 0xff);
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(if opaque {
        png::ColorType::Rgb
    } else {
        png::ColorType::Rgba
    });
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(invalid)?;
    // Row by row: no second copy of the picture.
    let mut stream = writer.stream_writer().map_err(invalid)?;
    let mut line = Vec::with_capacity(width as usize * 4);
    for row in pixels.chunks_exact(width as usize) {
        line.clear();
        if opaque {
            line.extend(row.iter().flat_map(|pixel| {
                let [b, g, r, _] = pixel.to_le_bytes();
                [r, g, b]
            }));
        } else {
            line.extend(row.iter().flat_map(|&pixel| {
                let [b, g, r, a] = pixel.to_le_bytes();
                let unpremul = |c: u8| match a {
                    0 => 0,
                    255 => c,
                    _ => {
                        let a = u32::from(a);
                        ((u32::from(c) * 255 + a / 2) / a).min(255) as u8
                    }
                };
                [unpremul(r), unpremul(g), unpremul(b), a]
            }));
        }
        io::Write::write_all(&mut stream, &line)?;
    }
    stream.finish().map_err(invalid)?;
    writer.finish().map_err(invalid)?;
    Ok(out)
}

pub fn scale_argb_cover(image: &ArgbImage, target_width: u32, target_height: u32) -> Vec<u32> {
    if target_width == 0 || target_height == 0 || image.width == 0 || image.height == 0 {
        return Vec::new();
    }
    let scale =
        (target_width as f64 / image.width as f64).max(target_height as f64 / image.height as f64);
    let visible_width = target_width as f64 / scale;
    let visible_height = target_height as f64 / scale;
    let source_left = (image.width as f64 - visible_width) / 2.0;
    let source_top = (image.height as f64 - visible_height) / 2.0;
    let mut output = vec![0; target_width as usize * target_height as usize];
    for y in 0..target_height {
        for x in 0..target_width {
            let source_x = source_left + (x as f64 + 0.5) / scale - 0.5;
            let source_y = source_top + (y as f64 + 0.5) / scale - 0.5;
            output[(y * target_width + x) as usize] = super::bilinear_sample(
                &image.pixels,
                image.width,
                image.height,
                source_x.clamp(0.0, (image.width - 1) as f64) as f32,
                source_y.clamp(0.0, (image.height - 1) as f64) as f32,
            );
        }
    }
    output
}

pub fn scale_argb_contain(image: &ArgbImage, target_width: u32, target_height: u32) -> Vec<u32> {
    if target_width == 0 || target_height == 0 || image.width == 0 || image.height == 0 {
        return Vec::new();
    }
    let scale =
        (target_width as f64 / image.width as f64).min(target_height as f64 / image.height as f64);
    let drawn_width = (image.width as f64 * scale).round().max(1.0) as u32;
    let drawn_height = (image.height as f64 * scale).round().max(1.0) as u32;
    let left = (target_width - drawn_width) / 2;
    let top = (target_height - drawn_height) / 2;
    let mut output = vec![0; target_width as usize * target_height as usize];
    for y in 0..drawn_height {
        for x in 0..drawn_width {
            let source_x = if drawn_width == 1 {
                0.0
            } else {
                x as f32 * (image.width - 1) as f32 / (drawn_width - 1) as f32
            };
            let source_y = if drawn_height == 1 {
                0.0
            } else {
                y as f32 * (image.height - 1) as f32 / (drawn_height - 1) as f32
            };
            output[((top + y) * target_width + left + x) as usize] = super::bilinear_sample(
                &image.pixels,
                image.width,
                image.height,
                source_x,
                source_y,
            );
        }
    }
    output
}

/// Scales a `width`×`height` pixel buffer to `target_width`×`target_height`
/// with bilinear sampling. Opaque (XRGB) sources come out solid.
pub fn scale_pixels(
    source: &[u32],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
    argb: bool,
) -> Vec<u32> {
    if target_width == 0
        || target_height == 0
        || width == 0
        || height == 0
        || source.len() != width as usize * height as usize
    {
        return Vec::new();
    }
    let scale_x = width as f32 / target_width as f32;
    let scale_y = height as f32 / target_height as f32;
    let mut output = Vec::with_capacity(target_width as usize * target_height as usize);
    for y in 0..target_height {
        let source_y = ((y as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (height - 1) as f32);
        for x in 0..target_width {
            let source_x = ((x as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (width - 1) as f32);
            let pixel = super::bilinear_sample(source, width, height, source_x, source_y);
            output.push(if argb { pixel } else { pixel | 0xff00_0000 });
        }
    }
    output
}

/// Shrinks premultiplied ARGB `source` to `target_width`×`target_height`
/// by averaging each target pixel's box of source pixels, so small icons
/// stay smooth. Targets larger than the source take the nearest pixel.
pub fn downscale_argb_box(
    source: &[u32],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Vec<u32> {
    let mut output = vec![0; target_width as usize * target_height as usize];
    if source.len() != width as usize * height as usize || width == 0 || height == 0 {
        return output;
    }
    for y in 0..target_height {
        for x in 0..target_width {
            output[(y * target_width + x) as usize] =
                box_sample(source, width, height, target_width, target_height, x, y);
        }
    }
    output
}

/// The average of the source box under target pixel `(x, y)`.
pub(crate) fn box_sample(
    source: &[u32],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
    x: u32,
    y: u32,
) -> u32 {
    let x0 = (u64::from(x) * u64::from(width) / u64::from(target_width)) as u32;
    let x1 = ((u64::from(x) + 1) * u64::from(width))
        .div_ceil(u64::from(target_width))
        .clamp(u64::from(x0) + 1, u64::from(width)) as u32;
    let y0 = (u64::from(y) * u64::from(height) / u64::from(target_height)) as u32;
    let y1 = ((u64::from(y) + 1) * u64::from(height))
        .div_ceil(u64::from(target_height))
        .clamp(u64::from(y0) + 1, u64::from(height)) as u32;
    let mut sum = [0u32; 4];
    for sy in y0..y1 {
        for sx in x0..x1 {
            let pixel = source[(sy * width + sx) as usize];
            for (channel, total) in sum.iter_mut().enumerate() {
                *total += (pixel >> (24 - channel * 8)) & 0xff;
            }
        }
    }
    let count = (x1 - x0) * (y1 - y0);
    sum.iter().enumerate().fold(0, |pixel, (channel, total)| {
        pixel | ((total + count / 2) / count) << (24 - channel * 8)
    })
}

fn premultiply(red: u8, green: u8, blue: u8, alpha: u8) -> u32 {
    let alpha_u32 = u32::from(alpha);
    let scale = |channel: u8| (u32::from(channel) * alpha_u32 + 127) / 255;
    alpha_u32 << 24 | scale(red) << 16 | scale(green) << 8 | scale(blue)
}

pub(crate) fn png_error(error: png::DecodingError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn decodes_rgba_to_premultiplied_argb_and_scales_cover() {
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 128, 0, 0, 255, 255])
                .unwrap();
        }
        let image = decode_png(Cursor::new(encoded)).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.pixels, [0x80800000, 0xff0000ff]);
        let scaled = scale_argb_cover(&image, 4, 2);
        assert_eq!(scaled.len(), 8);
        assert_eq!(scaled[0], 0x80800000);
        assert_eq!(scaled[3], 0xff0000ff);
        let contained = scale_argb_contain(&image, 4, 4);
        assert_eq!(contained.len(), 16);
        assert_eq!(&contained[..4], &[0; 4]);
        assert_ne!(contained[4], 0);
    }
}

#[cfg(test)]
mod box_tests {
    use super::*;

    #[test]
    fn box_downscale_averages_each_block() {
        // 4×2 → 2×1: each target pixel averages a 2×2 block.
        let source = [
            0xff00_0000,
            0xffff_ffff,
            0x0000_0000,
            0x0000_0000,
            0xff00_0000,
            0xffff_ffff,
            0xff20_4060,
            0xff20_4060,
        ];
        assert_eq!(
            downscale_argb_box(&source, 4, 2, 2, 1),
            [0xff80_8080, 0x8010_2030]
        );
    }

    #[test]
    fn box_sample_avoids_u32_multiplication_overflow() {
        // Large virtual dimensions whose (x + 1) * width exceeds u32::MAX.
        // Only the sampled pixel at (0, 0) needs to exist when x = 0, so test
        // near the right edge of a 1-row buffer of width 70_000 downscaled to 65_000.
        let width = 70_000u32;
        let target_width = 65_000u32;
        let source = vec![0xff12_3456; width as usize];
        assert_eq!(
            box_sample(&source, width, 1, target_width, 1, target_width - 1, 0),
            0xff12_3456
        );
    }
}

#[cfg(test)]
mod apng_tests {
    use super::*;

    /// A 1×1 APNG: frames of straight RGBA with blend and dispose ops.
    fn apng(frames: &[([u8; 4], png::BlendOp, png::DisposeOp)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(frames.len() as u32, 2).unwrap();
        let mut writer = encoder.write_header().unwrap();
        for (rgba, blend, dispose) in frames {
            writer.set_blend_op(*blend).unwrap();
            writer.set_dispose_op(*dispose).unwrap();
            writer.set_frame_delay(1, 20).unwrap();
            writer.write_image_data(rgba).unwrap();
        }
        writer.finish().unwrap();
        out
    }

    #[test]
    fn apng_frames_blend_over_and_dispose() {
        use png::{BlendOp::*, DisposeOp::*};
        let data = apng(&[
            ([255, 0, 0, 128], Source, None),
            ([0, 0, 255, 128], Over, Previous),
            ([0, 255, 0, 255], Over, Background),
            ([0, 0, 0, 0], Over, None),
        ]);
        let decoded = decode_png_frames(&data, 16).unwrap();
        assert_eq!(decoded.loops, 2);
        let frames = decoded.frames;
        let pixels: Vec<u32> = frames.iter().map(|f| f.image.pixels[0]).collect();
        // Red at half alpha; blue over it (Porter-Duff); back to red (the
        // blue frame disposed to previous) under opaque green; then
        // nothing over a cleared canvas.
        assert_eq!(pixels, [0x8080_0000, 0xc040_0080, 0xff00_ff00, 0x0000_0000]);
        assert_eq!(frames[0].delay, std::time::Duration::from_millis(50));
        // Too long for the pixel budget: the first frame alone.
        let decoded = decode_png_frames(&data, 2).unwrap();
        assert_eq!(decoded.frames.len(), 1);
    }

    /// Opaque pictures and those with alpha come back as they were, to
    /// what 8-bit straight alpha can hold.
    #[test]
    fn encoded_pictures_decode_to_the_same_pixels() {
        let (width, height) = (37, 23);
        let opaque: Vec<u32> = (0..width * height)
            .map(|i: u32| 0xff00_0000 | i.wrapping_mul(2_654_435_761) >> 8)
            .collect();
        let mut clear = opaque.clone();
        clear[5] = 0;
        clear[6] = 0x8040_0020;
        for pixels in [opaque, clear] {
            let png = encode_png(width, height, &pixels).unwrap();
            let image = decode_png(io::Cursor::new(png)).unwrap();
            assert_eq!((image.width, image.height), (width, height));
            assert_eq!(image.pixels, pixels);
        }
    }
}
