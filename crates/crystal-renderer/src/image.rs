use std::io::{self, BufRead, Seek};

const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgbImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

pub fn decode_png<R: BufRead + Seek>(reader: R) -> io::Result<ArgbImage> {
    let limits = png::Limits {
        bytes: MAX_DECODED_BYTES,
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
    if output_size == 0 || output_size > MAX_DECODED_BYTES {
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
    if pixel_count == 0 || pixel_count > MAX_DECODED_BYTES / 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG dimensions exceed Crystal's image limit",
        ));
    }
    let bytes = &bytes[..output.buffer_size()];
    let mut pixels = Vec::with_capacity(pixel_count);
    match output.color_type {
        png::ColorType::Rgba => {
            for pixel in bytes.as_chunks::<4>().0 {
                pixels.push(premultiply(pixel[0], pixel[1], pixel[2], pixel[3]));
            }
        }
        png::ColorType::Rgb => {
            for pixel in bytes.as_chunks::<3>().0 {
                pixels.push(
                    0xff00_0000
                        | u32::from(pixel[0]) << 16
                        | u32::from(pixel[1]) << 8
                        | u32::from(pixel[2]),
                );
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for pixel in bytes.as_chunks::<2>().0 {
                pixels.push(premultiply(pixel[0], pixel[0], pixel[0], pixel[1]));
            }
        }
        png::ColorType::Grayscale => {
            pixels.extend(bytes.iter().map(|gray| {
                0xff00_0000 | u32::from(*gray) << 16 | u32::from(*gray) << 8 | u32::from(*gray)
            }));
        }
        png::ColorType::Indexed => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PNG palette was not expanded",
            ));
        }
    }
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

pub fn open_png(path: &std::path::Path) -> io::Result<ArgbImage> {
    decode_png(std::io::BufReader::new(std::fs::File::open(path)?))
}

/// Encodes premultiplied ARGB pixels (`0xAARRGGBB`) as a straight-alpha RGBA8 PNG.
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
    let mut rgba = Vec::with_capacity(count * 4);
    for &pixel in pixels {
        let a = (pixel >> 24) & 0xff;
        let (r, g, b) = if a == 0 {
            (0, 0, 0)
        } else if a == 255 {
            ((pixel >> 16) & 0xff, (pixel >> 8) & 0xff, pixel & 0xff)
        } else {
            let unpremul = |c: u32| ((c * 255 + a / 2) / a).min(255);
            (
                unpremul((pixel >> 16) & 0xff),
                unpremul((pixel >> 8) & 0xff),
                unpremul(pixel & 0xff),
            )
        };
        rgba.extend_from_slice(&[r as u8, g as u8, b as u8, a as u8]);
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    writer
        .write_image_data(&rgba)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    drop(writer);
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
    let x0 = x * width / target_width;
    let x1 = ((x + 1) * width)
        .div_ceil(target_width)
        .clamp(x0 + 1, width);
    let y0 = y * height / target_height;
    let y1 = ((y + 1) * height)
        .div_ceil(target_height)
        .clamp(y0 + 1, height);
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

fn png_error(error: png::DecodingError) -> io::Error {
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
}
