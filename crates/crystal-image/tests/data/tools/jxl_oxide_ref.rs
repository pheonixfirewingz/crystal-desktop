//! Reads JPEG XL files with jxl-oxide, for crosscheck_jxl.py: jxl_oxide_ref IN OUT
//! writes each frame's width, height, ticks and float RGBA (sRGB) samples.
use jxl_oxide::{EnumColourEncoding, JxlImage, RenderingIntent};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut image = JxlImage::builder().open(&args[1]).unwrap();
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args[2]).unwrap());
    for at in 0..image.num_loaded_keyframes() {
        let render = image.render_frame(at).unwrap();
        let mut stream = render.stream();
        let (width, height, channels) = (stream.width(), stream.height(), stream.channels() as usize);
        let mut samples = vec![0f32; (width * height) as usize * channels];
        stream.write_to_buffer(&mut samples);
        for value in [width, height, render.duration()] {
            out.write_all(&value.to_le_bytes()).unwrap();
        }
        for p in samples.chunks(channels) {
            let rgba = match *p {
                [v] => [v, v, v, 1.0],
                [v, a] => [v, v, v, a],
                [r, g, b] => [r, g, b, 1.0],
                [r, g, b, a, ..] => [r, g, b, a],
                [] => unreachable!(),
            };
            for v in rgba {
                out.write_all(&v.to_le_bytes()).unwrap();
            }
        }
    }
}
