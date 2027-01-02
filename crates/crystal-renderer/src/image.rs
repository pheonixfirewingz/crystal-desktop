use crystal_image::ArgbImage;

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
            output[(y * target_width + x) as usize] = crate::bilinear_sample(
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
            output[((top + y) * target_width + left + x) as usize] = crate::bilinear_sample(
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
            let pixel = crate::bilinear_sample(source, width, height, source_x, source_y);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_to_cover_and_contain() {
        let image = ArgbImage {
            width: 2,
            height: 1,
            pixels: vec![0x8080_0000, 0xff00_00ff],
        };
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
