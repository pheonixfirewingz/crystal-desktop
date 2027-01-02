//! SVG filters, blending and masks, against the formulas of the specifications:
//! SVG 1.1 chapter 15, Filter Effects 1 and Compositing and Blending 1 (which
//! SVG 2 takes them from). The formulas are written out here once more, from
//! the text alone, and compared at many points.

use std::f64::consts::PI;

use crate::svg::*;

/// Rendered pixels without premultiplication are not comparable where alpha is
/// small, so everything is compared premultiplied, as `[a, r, g, b]` 0–255.
fn pixel(image: &crystal_image::ArgbImage, x: usize, y: usize) -> [f64; 4] {
    image.pixels[y * image.width as usize + x]
        .to_be_bytes()
        .map(f64::from)
}

/// Colours in 0–1, not premultiplied, as the pixel above.
fn premultiplied([r, g, b, a]: [f64; 4]) -> [f64; 4] {
    let [r, g, b, a] = [r, g, b, a].map(|value| value.clamp(0.0, 1.0));
    [a, r * a, g * a, b * a].map(|value| value * 255.0)
}

fn far(got: [f64; 4], want: [f64; 4]) -> f64 {
    let off = got.iter().zip(want).map(|(got, want)| (got - want).abs());
    off.fold(0.0, f64::max)
}

/// A filter over the whole drawing with sRGB arithmetic, on a red square.
fn filtered(primitives: &str) -> String {
    wrapped(&format!(
        r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB">{primitives}</filter>
        <rect x="20" y="20" width="40" height="40" fill="red" filter="url(#f)"/>"#
    ))
}

#[track_caller]
fn filters(cases: &[(&str, &str, &str)]) {
    let mut wrong = Vec::new();
    for (name, primitives, probes) in cases {
        let name = format!("filter {name}");
        let result = std::panic::catch_unwind(|| {
            whole_within(&name, &filtered(primitives), (100, 100), probes, 3);
        });
        if let Err(panic) = result {
            wrong.push(panic.downcast_ref::<String>().cloned().unwrap_or(name));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The reference code of section 15.24.
struct Turbulence {
    lattice: [usize; 514],
    gradient: Vec<[[f64; 2]; 514]>,
}

#[derive(Clone, Copy)]
struct Stitch {
    width: i64,
    height: i64,
    wrap_x: i64,
    wrap_y: i64,
}

impl Turbulence {
    fn new(seed: i64) -> Self {
        const M: i64 = 2_147_483_647;
        let mut seed = if seed <= 0 {
            -(seed % (M - 1)) + 1
        } else {
            seed
        };
        seed = seed.min(M - 1);
        let mut random = || {
            seed = 16_807 * (seed % 127_773) - 2_836 * (seed / 127_773);
            if seed <= 0 {
                seed += M;
            }
            seed
        };
        let mut lattice = [0; 514];
        let mut gradient = vec![[[0.0; 2]; 514]; 4];
        for channel in &mut gradient {
            for vector in &mut channel[..256] {
                let x = (random() % 512 - 256) as f64 / 256.0;
                let y = (random() % 512 - 256) as f64 / 256.0;
                let length = x.hypot(y);
                *vector = [x / length, y / length];
            }
        }
        for (at, value) in lattice[..256].iter_mut().enumerate() {
            *value = at;
        }
        for at in (1..256).rev() {
            lattice.swap(at, (random() % 256) as usize);
        }
        for at in 0..258 {
            lattice[256 + at] = lattice[at];
            for channel in &mut gradient {
                channel[256 + at] = channel[at];
            }
        }
        Self { lattice, gradient }
    }

    fn noise(&self, channel: usize, [x, y]: [f64; 2], stitch: Option<Stitch>) -> f64 {
        let (x, y) = (x + 4096.0, y + 4096.0);
        let (mut left, mut top) = (x as i64, y as i64);
        let (mut right, mut bottom) = (left + 1, top + 1);
        let (rx0, ry0) = (x.fract(), y.fract());
        let (rx1, ry1) = (rx0 - 1.0, ry0 - 1.0);
        if let Some(stitch) = stitch {
            for side in [&mut left, &mut right] {
                if *side >= stitch.wrap_x {
                    *side -= stitch.width;
                }
            }
            for side in [&mut top, &mut bottom] {
                if *side >= stitch.wrap_y {
                    *side -= stitch.height;
                }
            }
        }
        let [left, right, top, bottom] = [left, right, top, bottom].map(|at| (at & 255) as usize);
        let (i, j) = (self.lattice[left], self.lattice[right]);
        let curve = |t: f64| t * t * (3.0 - 2.0 * t);
        let (sx, sy) = (curve(rx0), curve(ry0));
        let part = |at: usize, x: f64, y: f64| {
            let [a, b] = self.gradient[channel][self.lattice[at]];
            x * a + y * b
        };
        let (u, v) = (part(i + top, rx0, ry0), part(j + top, rx1, ry0));
        let a = u + sx * (v - u);
        let (u, v) = (part(i + bottom, rx0, ry1), part(j + bottom, rx1, ry1));
        let b = u + sx * (v - u);
        a + sy * (b - a)
    }

    /// `tile`: x, y, width, height, when stitching.
    fn at(
        &self,
        channel: usize,
        point: [f64; 2],
        mut frequency: [f64; 2],
        octaves: u32,
        fractal: bool,
        tile: Option<[f64; 4]>,
    ) -> f64 {
        let mut stitch = tile.map(|[x, y, width, height]| {
            for (frequency, size) in frequency.iter_mut().zip([width, height]) {
                if *frequency != 0.0 {
                    let low = (size * *frequency).floor() / size;
                    let high = (size * *frequency).ceil() / size;
                    *frequency = if *frequency / low < high / *frequency {
                        low
                    } else {
                        high
                    };
                }
            }
            let (across, down) = (
                (width * frequency[0] + 0.5) as i64,
                (height * frequency[1] + 0.5) as i64,
            );
            Stitch {
                width: across,
                height: down,
                wrap_x: (x * frequency[0] + 4096.0 + across as f64) as i64,
                wrap_y: (y * frequency[1] + 4096.0 + down as f64) as i64,
            }
        });
        let mut at = [point[0] * frequency[0], point[1] * frequency[1]];
        let (mut sum, mut ratio) = (0.0, 1.0);
        for _ in 0..octaves {
            let noise = self.noise(channel, at, stitch);
            sum += if fractal { noise } else { noise.abs() } / ratio;
            at = at.map(|value| value * 2.0);
            ratio *= 2.0;
            if let Some(stitch) = &mut stitch {
                stitch.width *= 2;
                stitch.height *= 2;
                stitch.wrap_x = 2 * stitch.wrap_x - 4096;
                stitch.wrap_y = 2 * stitch.wrap_y - 4096;
            }
        }
        if fractal { (sum + 1.0) / 2.0 } else { sum }
    }
}

fn to_srgb(linear: f64) -> f64 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

#[test]
fn turbulence() {
    // Section 15.24 gives "the exact algorithm" and a colour for each point,
    // but not which point of a pixel is meant: its corner or its middle.
    // librsvg and resvg do not wrap at the right and bottom edges of a stitched
    // tile, which is what stitching is ("copy the lattice vector from the
    // opposite edge"); they confirm the frequency and the rest of the tile.
    let mut wrong = Vec::new();
    for (attributes, frequency, octaves, seed, fractal, stitch, linear) in [
        (
            r#"baseFrequency="0.05""#,
            [0.05, 0.05],
            1,
            0,
            false,
            false,
            false,
        ),
        (
            r#"type="turbulence" baseFrequency="0.05" numOctaves="2""#,
            [0.05, 0.05],
            2,
            0,
            false,
            false,
            false,
        ),
        (
            r#"type="turbulence" baseFrequency="0.02 0.11" numOctaves="4" seed="7""#,
            [0.02, 0.11],
            4,
            7,
            false,
            false,
            false,
        ),
        (
            r#"type="fractalNoise" baseFrequency="0.05""#,
            [0.05, 0.05],
            1,
            0,
            true,
            false,
            false,
        ),
        (
            r#"type="fractalNoise" baseFrequency="0.03,0.08" numOctaves="3" seed="1""#,
            [0.03, 0.08],
            3,
            1,
            true,
            false,
            false,
        ),
        // "truncated, i.e. rounded to the closest integer value towards zero"
        (
            r#"type="fractalNoise" baseFrequency="0.1" seed="5.9""#,
            [0.1, 0.1],
            1,
            5,
            true,
            false,
            false,
        ),
        (
            r#"type="fractalNoise" baseFrequency="0.1" seed="-3.9""#,
            [0.1, 0.1],
            1,
            -3,
            true,
            false,
            false,
        ),
        (
            r#"type="fractalNoise" baseFrequency="0 0.1""#,
            [0.0, 0.1],
            1,
            0,
            true,
            false,
            false,
        ),
        (
            r#"type="fractalNoise" baseFrequency="0.043 0.066" stitchTiles="stitch" numOctaves="2""#,
            [0.043, 0.066],
            2,
            0,
            true,
            true,
            false,
        ),
        (
            r#"baseFrequency="0.043 0.066" stitchTiles="stitch" seed="3""#,
            [0.043, 0.066],
            1,
            3,
            false,
            true,
            false,
        ),
        (
            r#"baseFrequency="0.05" stitchTiles="noStitch" numOctaves="8""#,
            [0.05, 0.05],
            8,
            0,
            false,
            false,
            false,
        ),
        (
            r#"type="fractalNoise" baseFrequency="0.05" color-interpolation-filters="linearRGB""#,
            [0.05, 0.05],
            1,
            0,
            true,
            false,
            true,
        ),
    ] {
        let text = filtered(&format!("<feTurbulence {attributes}/>"));
        let image = render(attributes, text.as_bytes(), 1.0);
        let source = Turbulence::new(seed);
        let tile = stitch.then_some([0.0, 0.0, 100.0, 100.0]);
        let worst = [0.0, 0.5].map(|middle| {
            let mut worst = (0.0, 0, 0);
            for y in (0..100).step_by(3) {
                for x in (0..100).step_by(3) {
                    let point = [x as f64 + middle, y as f64 + middle];
                    let mut color = [0, 1, 2, 3].map(|channel| {
                        source
                            .at(channel, point, frequency, octaves, fractal, tile)
                            .clamp(0.0, 1.0)
                    });
                    if linear {
                        color[..3]
                            .iter_mut()
                            .for_each(|value| *value = to_srgb(*value));
                    }
                    let off = far(pixel(&image, x, y), premultiplied(color));
                    if off > worst.0 {
                        worst = (off, x, y);
                    }
                }
            }
            worst
        });
        if worst[0].0.min(worst[1].0) > 3.0 {
            wrong.push(format!("{attributes}: off by (how much, x, y) {worst:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn turbulence_without_a_picture() {
    filters(&[
        // No frequency: noise at one lattice point is 0, so clear, or half.
        (
            "turbulence of no frequency",
            "<feTurbulence/>",
            "10,10 none; 90,90 none",
        ),
        (
            "noise of no frequency",
            r#"<feTurbulence type="fractalNoise"/>"#,
            "10,10 #80808080; 90,90 #80808080",
        ),
        (
            "turbulence of no octaves",
            r#"<feTurbulence baseFrequency="0.1" numOctaves="0"/>"#,
            "10,10 none; 47,63 none",
        ),
        (
            "turbulence in a region",
            r#"<feTurbulence type="fractalNoise" x="10" y="10" width="20" height="20"/>"#,
            "12,12 #80808080; 28,28 #80808080; 33,20 none; 20,7 none",
        ),
    ]);
    for bad in ["-0.1", "x", "1e9", "NaN"] {
        let text = filtered(&format!(
            r#"<feTurbulence baseFrequency="{bad}" numOctaves="999999" seed="1e30"/>"#
        ));
        survives("turbulence", text.as_bytes());
    }
}

#[test]
fn displacement() {
    // Section 15.15: P'(x,y) = P(x + scale * (XC - .5), y + scale * (YC - .5)).
    // The square covers 20 to 60. Every channel but the chosen ones is wrong.
    let with = |map: &str, attributes: &str| {
        format!(
            r#"<feFlood {map} result="m"/><feDisplacementMap in="SourceGraphic" in2="m" {attributes}/>"#
        )
    };
    let left = "12,40 #ff0000; 47,40 #ff0000; 53,40 none; 7,40 none; 30,22 #ff0000; 30,17 none";
    let up = "40,12 #ff0000; 40,47 #ff0000; 40,53 none; 40,7 none; 22,30 #ff0000; 17,30 none";
    let same = "22,22 #ff0000; 57,57 #ff0000; 17,40 none; 63,40 none; 40,17 none; 40,63 none";
    // 0.5 is not among 8-bit values, but near enough to it.
    filters(&[
        (
            "displace by red",
            &with(
                r##"flood-color="#ff8000""##,
                r#"scale="20" xChannelSelector="R" yChannelSelector="G""#,
            ),
            left,
        ),
        (
            "displace by green",
            &with(
                r##"flood-color="#80ff00""##,
                r#"scale="20" xChannelSelector="G" yChannelSelector="R""#,
            ),
            left,
        ),
        (
            "displace by blue",
            &with(
                r##"flood-color="#0080ff""##,
                r#"scale="20" xChannelSelector="B" yChannelSelector="G""#,
            ),
            left,
        ),
        (
            "displace by alpha",
            &with(
                r##"flood-color="#80ff00""##,
                r#"scale="20" xChannelSelector="A" yChannelSelector="R""#,
            ),
            left,
        ),
        (
            "displace down the page",
            &with(
                r##"flood-color="#80ff00""##,
                r#"scale="20" xChannelSelector="R" yChannelSelector="G""#,
            ),
            up,
        ),
        (
            "displace backwards",
            &with(
                r##"flood-color="#008000""##,
                r#"scale="-20" xChannelSelector="R" yChannelSelector="G""#,
            ),
            left,
        ),
        // Alpha is the default, and full: both ways by half the scale.
        (
            "displace by default",
            &with(r#"flood-color="blue""#, r#"scale="20""#),
            "12,12 #ff0000; 47,47 #ff0000; 53,40 none; 7,20 none",
        ),
        (
            "displace by nothing",
            &with(r#"flood-color="blue""#, ""),
            same,
        ),
        // Colours are taken without premultiplication.
        (
            "displace by a clear map",
            &with(
                r##"flood-color="#ff8000" flood-opacity="0.5""##,
                r#"scale="20" xChannelSelector="R" yChannelSelector="A""#,
            ),
            left,
        ),
        (
            "displace each half its own way",
            r##"<feFlood flood-color="#808080" result="a"/><feFlood x="0" y="0" width="100" height="40" flood-color="#ff8080" result="b"/>
            <feMerge result="m"><feMergeNode in="a"/><feMergeNode in="b"/></feMerge>
            <feDisplacementMap in="SourceGraphic" in2="m" scale="40" xChannelSelector="R" yChannelSelector="G"/>"##,
            "2,30 #ff0000; 37,30 #ff0000; 43,30 none; 22,50 #ff0000; 57,50 #ff0000; 17,50 none",
        ),
        // What lies outside the picture is clear.
        (
            "displace from outside",
            &with(
                r##"flood-color="#ff8080""##,
                r#"scale="2000" xChannelSelector="R" yChannelSelector="G""#,
            ),
            "40,40 none; 2,2 none",
        ),
    ]);
    // The map is read in linear light unless told otherwise: 188 is one half.
    let text = wrapped(
        r##"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feFlood flood-color="#ffbc00" result="m"/>
        <feDisplacementMap in="SourceGraphic" in2="m" scale="20" xChannelSelector="R" yChannelSelector="G"/></filter>
        <rect x="20" y="20" width="40" height="40" fill="red" filter="url(#f)"/>"##,
    );
    whole_within(
        "filter displace in linear light",
        &text,
        (100, 100),
        left,
        3,
    );
    // 'scale' follows primitiveUnits: half the box, 40 wide and high.
    let text = wrapped(
        r##"<filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="objectBoundingBox" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB">
        <feFlood x="-1" y="-1" width="4" height="4" flood-color="#ff8000" result="m"/><feDisplacementMap x="-1" y="-1" width="4" height="4" in="SourceGraphic" in2="m" scale="0.5" xChannelSelector="R" yChannelSelector="G"/></filter>
        <rect x="20" y="20" width="40" height="40" fill="red" filter="url(#f)"/>"##,
    );
    whole_within("filter displace in box units", &text, (100, 100), left, 3);
}

#[test]
fn convolution() {
    // Section 15.13. The kernel is turned by 180 degrees over the source:
    // its first number falls on the pixel to the lower right. At own size,
    // where a pixel is a unit; the square covers 20 to 59.
    for (name, attributes, probes) in [
        (
            "moved left",
            r#"order="3" kernelMatrix="1 0 0 0 0 0 0 0 0""#,
            "19.5,19.5 #ff0000; 58.5,58.5 #ff0000; 59.5,40 none; 18.5,40 none",
        ),
        (
            "order across",
            r#"order="3 1" kernelMatrix="1 0 0""#,
            "19.5,20.5 #ff0000; 19.5,19.5 none; 59.5,40.5 none; 58.5,40.5 #ff0000",
        ),
        (
            "order down",
            r#"order="1,3" kernelMatrix="1 0 0""#,
            "20.5,19.5 #ff0000; 19.5,19.5 none; 40.5,59.5 none; 40.5,58.5 #ff0000",
        ),
        (
            "target",
            r#"order="5 1" targetX="0" kernelMatrix="0 0 0 0 1""#,
            "20.5,40.5 #ff0000; 19.5,40.5 none; 59.5,40.5 #ff0000",
        ),
        (
            "target at the end",
            r#"order="3" targetX="2" targetY="2" kernelMatrix="0 0 0 0 0 0 0 0 1""#,
            "18.5,18.5 none; 20.5,20.5 none; 22.5,22.5 #ff0000; 61.5,61.5 #ff0000; 62.5,40.5 none",
        ),
        (
            "divisor",
            r#"order="1" kernelMatrix="1" divisor="2""#,
            "40.5,40.5 #ff000080; 10.5,10.5 none",
        ),
        (
            "even order",
            r#"order="2" kernelMatrix="0 0 0 1""#,
            "20.5,20.5 none; 21.5,21.5 #ff0000; 60.5,60.5 #ff0000; 61.5,40.5 none",
        ),
        // The sum is 0, so the divisor is 1. Inside, everything cancels.
        (
            "edges",
            r#"order="3 1" kernelMatrix="-1 0 1" preserveAlpha="false""#,
            "40.5,40.5 none; 20.5,40.5 none; 59.5,40.5 #ff0000",
        ),
        // Alpha is kept, and colours taken without it.
        (
            "preserve alpha",
            r#"order="1" kernelMatrix="1" divisor="2" preserveAlpha="true""#,
            "40.5,40.5 #800000; 10.5,10.5 none",
        ),
        (
            "bias with alpha kept",
            r#"order="1" kernelMatrix="1" bias="0.5" divisor="2" preserveAlpha="true""#,
            "40.5,40.5 #ff8080; 10.5,10.5 none",
        ),
    ] {
        let text = filtered(&format!("<feConvolveMatrix {attributes}/>"));
        let image = render(name, text.as_bytes(), 1.0);
        compare(
            &format!("convolution {name}"),
            &image,
            (100, 100),
            probes,
            3,
        );
    }
    // At the border of the picture: a kernel that looks 3 to the left.
    for (mode, edge) in [
        ("none", "none"),
        ("duplicate", "#ff0000"),
        ("wrap", "#0000ff"),
        ("", "#ff0000"),
    ] {
        let mode = if mode.is_empty() {
            String::new()
        } else {
            format!(r#"edgeMode="{mode}""#)
        };
        let text = wrapped(&format!(
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB"><feConvolveMatrix order="4 1" targetX="3" {mode} kernelMatrix="0 0 0 1"/></filter>
            <g filter="url(#f)"><rect width="50" height="100" fill="red"/><rect x="50" width="50" height="100" fill="blue"/></g>"#
        ));
        let image = render(&mode, text.as_bytes(), 1.0);
        let probes = format!("1.5,50 {edge}; 10.5,50 #ff0000; 51.5,50 #ff0000; 53.5,50 #0000ff");
        compare(
            &format!("convolution at the edge, {mode}"),
            &image,
            (100, 100),
            &probes,
            3,
        );
    }
    // Errors: a divisor of 0, a list of another length, orders that are not
    // whole or positive, a target outside.
    for attributes in [
        r#"order="3""#,
        r#"order="3" kernelMatrix="1 2 3""#,
        r#"order="0" kernelMatrix="1""#,
        r#"order="-3" kernelMatrix="1""#,
        r#"order="1.5" kernelMatrix="1""#,
        r#"order="1" kernelMatrix="1" divisor="0""#,
        r#"order="1" kernelMatrix="1" targetX="1""#,
        r#"order="1" kernelMatrix="1" targetY="-1""#,
        r#"order="1000000000" kernelMatrix="1""#,
        r#"order="1" kernelMatrix="1" kernelUnitLength="0""#,
        r#"order="1" kernelMatrix="1" kernelUnitLength="0.0001 1e9""#,
    ] {
        survives(
            attributes,
            filtered(&format!("<feConvolveMatrix {attributes}/>")).as_bytes(),
        );
    }
}

type Vector = [f64; 3];

fn unit([x, y, z]: Vector) -> Vector {
    let length = (x * x + y * y + z * z).sqrt();
    [x / length, y / length, z / length]
}

fn dot(a: Vector, b: Vector) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

enum Light {
    Distant {
        azimuth: f64,
        elevation: f64,
    },
    Point(Vector),
    Spot {
        from: Vector,
        to: Vector,
        exponent: f64,
        cone: Option<f64>,
    },
}

impl Light {
    fn element(&self) -> String {
        match self {
            Self::Distant { azimuth, elevation } => {
                format!(r#"<feDistantLight azimuth="{azimuth}" elevation="{elevation}"/>"#)
            }
            Self::Point([x, y, z]) => format!(r#"<fePointLight x="{x}" y="{y}" z="{z}"/>"#),
            Self::Spot {
                from: [x, y, z],
                to: [tx, ty, tz],
                exponent,
                cone,
            } => {
                let cone = cone.map_or(String::new(), |cone| {
                    format!(r#"limitingConeAngle="{cone}""#)
                });
                format!(
                    r#"<feSpotLight x="{x}" y="{y}" z="{z}" pointsAtX="{tx}" pointsAtY="{ty}" pointsAtZ="{tz}" specularExponent="{exponent}" {cone}/>"#
                )
            }
        }
    }

    /// The direction to the light and its strength at a point. None at the
    /// edge of a cone, which may be smoothed.
    fn at(&self, point: Vector) -> Option<(Vector, f64)> {
        let towards = |[x, y, z]: Vector| unit([x - point[0], y - point[1], z - point[2]]);
        Some(match self {
            Self::Distant { azimuth, elevation } => {
                let (azimuth, elevation) = (azimuth * PI / 180.0, elevation * PI / 180.0);
                let flat = elevation.cos();
                (
                    [azimuth.cos() * flat, azimuth.sin() * flat, elevation.sin()],
                    1.0,
                )
            }
            Self::Point(from) => (towards(*from), 1.0),
            Self::Spot {
                from,
                to,
                exponent,
                cone,
            } => {
                let light = towards(*from);
                let axis = unit([to[0] - from[0], to[1] - from[1], to[2] - from[2]]);
                let along = -dot(light, axis);
                let strength = if along <= 0.0 {
                    0.0
                } else {
                    along.powf(*exponent)
                };
                match cone {
                    Some(cone) => {
                        let off = along.clamp(-1.0, 1.0).acos() * 180.0 / PI - cone.abs();
                        if off.abs() < 3.0 {
                            return None;
                        }
                        (light, if off > 0.0 { 0.0 } else { strength })
                    }
                    None => (light, strength),
                }
            }
        })
    }
}

#[test]
fn lighting() {
    // Sections 15.14 and 15.22, with the surface flat, or a ramp whose alpha
    // rises by 3/255 for each pixel. The filters printed there come to
    // twice the difference of neighbours: Nx = -surfaceScale * 6/255.
    let lights = [
        (
            "distant from the right",
            Light::Distant {
                azimuth: 0.0,
                elevation: 45.0,
            },
        ),
        (
            "distant from below",
            Light::Distant {
                azimuth: 90.0,
                elevation: 30.0,
            },
        ),
        (
            "distant behind",
            Light::Distant {
                azimuth: 200.0,
                elevation: 100.0,
            },
        ),
        (
            "distant under the page",
            Light::Distant {
                azimuth: 0.0,
                elevation: -30.0,
            },
        ),
        ("point", Light::Point([30.0, 60.0, 40.0])),
        (
            "spot",
            Light::Spot {
                from: [50.0, 20.0, 60.0],
                to: [50.0, 60.0, 0.0],
                exponent: 1.0,
                cone: None,
            },
        ),
        (
            "sharp spot",
            Light::Spot {
                from: [50.0, 50.0, 50.0],
                to: [40.0, 50.0, 0.0],
                exponent: 8.0,
                cone: None,
            },
        ),
        (
            "spot in a cone",
            Light::Spot {
                from: [50.0, 50.0, 50.0],
                to: [50.0, 50.0, 0.0],
                exponent: 1.0,
                cone: Some(30.0),
            },
        ),
        (
            "spot in a negative cone",
            Light::Spot {
                from: [50.0, 50.0, 50.0],
                to: [50.0, 50.0, 0.0],
                exponent: 2.0,
                cone: Some(-25.0),
            },
        ),
    ];
    let color = [1.0, 0.8, 0.4];
    let mut wrong = Vec::new();
    for ramp in [false, true] {
        for (name, light) in &lights {
            for (surface, constant, shine) in [
                (20.0, 0.9, None),
                (30.0, 0.8, Some(1.0)),
                (10.0, 1.2, Some(12.0)),
            ] {
                let light_element = light.element();
                let element = match shine {
                    None => format!(
                        r##"<feDiffuseLighting surfaceScale="{surface}" diffuseConstant="{constant}" lighting-color="#ffcc66">{light_element}</feDiffuseLighting>"##
                    ),
                    Some(shine) => format!(
                        r##"<feSpecularLighting surfaceScale="{surface}" specularConstant="{constant}" specularExponent="{shine}" lighting-color="#ffcc66">{light_element}</feSpecularLighting>"##
                    ),
                };
                // Steps of 1 unit, each of one alpha.
                let bars: String = if ramp {
                    (0..80)
                        .map(|x| {
                            format!(
                                r#"<rect x="{x}" width="1" height="100" fill-opacity="{}"/>"#,
                                f64::from(x) * 3.0 / 255.0
                            )
                        })
                        .collect()
                } else {
                    r#"<rect width="100" height="100"/>"#.to_owned()
                };
                let text = wrapped(&format!(
                    r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB">{element}</filter><g filter="url(#f)">{bars}</g>"#
                ));
                let name = format!("{name}, ramp {ramp}, shine {shine:?}");
                let image = render(&name, text.as_bytes(), 1.0);
                let slope = if ramp { -surface * 6.0 / 255.0 } else { 0.0 };
                let normal = unit([slope, 0.0, 1.0]);
                // Whether a pixel's light falls on its corner or its middle
                // is open; it moves the result a little.
                let mut worst = [0.0, 0.5].map(|_| (0.0, String::new()));
                for (middle, worst) in [0.0, 0.5].into_iter().zip(&mut worst) {
                    for y in (5..95).step_by(9) {
                        for x in (5..75).step_by(7) {
                            let height = if ramp { x as f64 * 3.0 / 255.0 } else { 1.0 } * surface;
                            let Some((direction, strength)) =
                                light.at([x as f64 + middle, y as f64 + middle, height])
                            else {
                                continue;
                            };
                            let want = match shine {
                                None => {
                                    let value =
                                        constant * dot(normal, direction).max(0.0) * strength;
                                    let [r, g, b] = color.map(|part| value * part);
                                    premultiplied([r, g, b, 1.0])
                                }
                                Some(shine) => {
                                    let half =
                                        unit([direction[0], direction[1], direction[2] + 1.0]);
                                    let value = constant
                                        * dot(normal, half).max(0.0).powf(shine)
                                        * strength;
                                    let [r, g, b] =
                                        color.map(|part| (value * part).clamp(0.0, 1.0) * 255.0);
                                    [r.max(g).max(b), r, g, b]
                                }
                            };
                            let off = far(pixel(&image, x, y), want);
                            if off > worst.0 {
                                *worst = (
                                    off,
                                    format!(
                                        "at ({x}, {y}) {:?}, not {want:?}",
                                        pixel(&image, x, y)
                                    ),
                                );
                            }
                        }
                    }
                }
                let best = if worst[0].0 < worst[1].0 {
                    &worst[0]
                } else {
                    &worst[1]
                };
                if best.0 > 5.0 {
                    wrong.push(format!("{name}: off by {:.1} {}", best.0, best.1));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn lighting_defaults_and_errors() {
    let above = r#"<feDistantLight elevation="90"/>"#;
    filters(&[
        (
            "light white by default",
            &format!("<feDiffuseLighting>{above}</feDiffuseLighting>"),
            "40,40 #ffffff; 80,80 #ffffff",
        ),
        // Azimuth and elevation 0: along the page, so a flat one is dark.
        (
            "light from nowhere given",
            "<feDiffuseLighting><feDistantLight/></feDiffuseLighting>",
            "10,10 #000000; 90,90 #000000",
        ),
        (
            "light in the current colour",
            &format!(
                r#"<feDiffuseLighting color="lime" lighting-color="currentColor">{above}</feDiffuseLighting>"#
            ),
            "40,40 #00ff00",
        ),
        // The lit area is the subregion, not the source.
        (
            "light in a region",
            &format!(
                r#"<feDiffuseLighting x="10" y="10" width="20" height="20">{above}</feDiffuseLighting>"#
            ),
            "12,12 #ffffff; 33,20 none",
        ),
        (
            "shine by default",
            &format!("<feSpecularLighting>{above}</feSpecularLighting>"),
            "40,40 #ffffff; 80,80 #ffffff",
        ),
    ]);
    for bad in [
        "<feDiffuseLighting/>",
        "<feSpecularLighting/>",
        r#"<feDiffuseLighting surfaceScale="1e30"><fePointLight z="1e30"/></feDiffuseLighting>"#,
        r#"<feSpecularLighting specularExponent="1e9"><feSpotLight/></feSpecularLighting>"#,
        r#"<feDiffuseLighting diffuseConstant="-1" kernelUnitLength="0 -1"><feSpotLight limitingConeAngle="1e9"/></feDiffuseLighting>"#,
        r#"<feDiffuseLighting><feDistantLight azimuth="x"/><fePointLight/></feDiffuseLighting>"#,
    ] {
        survives(bad, filtered(bad).as_bytes());
    }
}

#[test]
fn transfer_functions() {
    // Section 15.11, for each function over all levels of a ramp.
    let steps = |values: &'static [f64]| {
        move |c: f64| values[((c * values.len() as f64) as usize).min(values.len() - 1)]
    };
    let table = |values: &'static [f64]| {
        move |c: f64| {
            let last = values.len() - 1;
            let at = ((c * last as f64) as usize).min(last.saturating_sub(1));
            let next = values[(at + 1).min(last)];
            values[at] + (c * last as f64 - at as f64) * (next - values[at])
        }
    };
    type Function = Box<dyn Fn(f64) -> f64>;
    let cases: Vec<(&str, Function)> = vec![
        (r#"type="identity""#, Box::new(|c| c)),
        ("", Box::new(|c| c)),
        (r#"type="linear""#, Box::new(|c| c)),
        (
            r#"type="linear" slope="2" intercept="-0.5""#,
            Box::new(|c| 2.0 * c - 0.5),
        ),
        (
            r#"type="linear" slope="0" intercept="0.25""#,
            Box::new(|_| 0.25),
        ),
        (r#"type="gamma""#, Box::new(|c| c)),
        (
            r#"type="gamma" amplitude="2" exponent="3" offset="-0.1""#,
            Box::new(|c| 2.0 * c.powi(3) - 0.1),
        ),
        (r#"type="gamma" exponent="0""#, Box::new(|_| 1.0)),
        (
            r#"type="gamma" exponent="0.5" amplitude="0.5""#,
            Box::new(|c| 0.5 * c.sqrt()),
        ),
        (
            r#"type="table" tableValues="0 0.5 0.1 1""#,
            Box::new(table(&[0.0, 0.5, 0.1, 1.0])),
        ),
        (
            r#"type="table" tableValues="1,0""#,
            Box::new(table(&[1.0, 0.0])),
        ),
        (r#"type="table" tableValues="0.3""#, Box::new(|_| 0.3)),
        (
            r#"type="table" tableValues="-1 2""#,
            Box::new(table(&[-1.0, 2.0])),
        ),
        // "An empty list results in an identity transfer function."
        (r#"type="table" tableValues="""#, Box::new(|c| c)),
        (r#"type="table""#, Box::new(|c| c)),
        (
            r#"type="discrete" tableValues="0 0.5 0.1 1""#,
            Box::new(steps(&[0.0, 0.5, 0.1, 1.0])),
        ),
        (r#"type="discrete" tableValues="0.7""#, Box::new(|_| 0.7)),
        (r#"type="discrete" tableValues="""#, Box::new(|c| c)),
    ];
    let bars: String = (0..100u32)
        .map(|x| {
            format!(
                r##"<rect x="{x}" width="1" height="100" fill="#{0:02x}{0:02x}{0:02x}"/>"##,
                x * 255 / 99
            )
        })
        .collect();
    let mut wrong = Vec::new();
    for (attributes, function) in &cases {
        for (channel, letter) in ["R", "G", "B"].iter().enumerate() {
            let text = wrapped(&format!(
                r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB"><feComponentTransfer><feFunc{letter} {attributes}/></feComponentTransfer></filter><g filter="url(#f)">{bars}</g>"#
            ));
            let image = render(attributes, text.as_bytes(), 1.0);
            for x in 0..100 {
                let level = f64::from(x as u32 * 255 / 99) / 255.0;
                let mut want = [level, level, level, 1.0];
                want[channel] = function(level);
                // A step falls right on some levels; either side is right.
                let beside = function(level - 1e-6);
                let mut other = want;
                other[channel] = beside;
                let got = pixel(&image, x, 50);
                if far(got, premultiplied(want)).min(far(got, premultiplied(other))) > 2.0 {
                    wrong.push(format!(
                        "feFunc{letter} {attributes}: {level} becomes {got:?}, not {want:?}"
                    ));
                    break;
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    filters(&[
        // Of several functions for a channel the last counts; alpha of 0 too.
        (
            "transfer the last",
            r#"<feComponentTransfer><feFuncR type="linear" slope="0"/><feFuncR type="identity"/></feComponentTransfer>"#,
            "40,40 #ff0000",
        ),
        (
            "transfer alpha",
            r#"<feComponentTransfer><feFuncA type="table" tableValues="0.5 1"/></feComponentTransfer>"#,
            "40,40 #ff0000; 80,80 #00000080",
        ),
        (
            "transfer nothing",
            "<feComponentTransfer/>",
            "40,40 #ff0000; 80,80 none",
        ),
    ]);
}

#[test]
fn color_matrices() {
    // Section 15.10. A matrix in its columns, over colours with alpha too.
    let matrix = [
        [0.2, 0.3, 0.1, 0.0, 0.1],
        [0.5, -0.4, 0.3, 0.2, 0.0],
        [0.0, 0.0, 1.0, -0.5, 0.25],
        [0.1, 0.0, 0.2, 0.6, 0.1],
    ];
    let hue = |angle: f64| {
        let (s, c) = (angle * PI / 180.0).sin_cos();
        [
            [
                0.213 + c * 0.787 - s * 0.213,
                0.715 - c * 0.715 - s * 0.715,
                0.072 - c * 0.072 + s * 0.928,
                0.0,
                0.0,
            ],
            [
                0.213 - c * 0.213 + s * 0.143,
                0.715 + c * 0.285 + s * 0.140,
                0.072 - c * 0.072 - s * 0.283,
                0.0,
                0.0,
            ],
            [
                0.213 - c * 0.213 - s * 0.787,
                0.715 - c * 0.715 + s * 0.715,
                0.072 + c * 0.928 + s * 0.072,
                0.0,
                0.0,
            ],
            [0.0, 0.0, 0.0, 1.0, 0.0],
        ]
    };
    let saturate = |s: f64| {
        [
            [
                0.213 + 0.787 * s,
                0.715 - 0.715 * s,
                0.072 - 0.072 * s,
                0.0,
                0.0,
            ],
            [
                0.213 - 0.213 * s,
                0.715 + 0.285 * s,
                0.072 - 0.072 * s,
                0.0,
                0.0,
            ],
            [
                0.213 - 0.213 * s,
                0.715 - 0.715 * s,
                0.072 + 0.928 * s,
                0.0,
                0.0,
            ],
            [0.0, 0.0, 0.0, 1.0, 0.0],
        ]
    };
    let luminance = [
        [0.0; 5],
        [0.0; 5],
        [0.0; 5],
        [0.2125, 0.7154, 0.0721, 0.0, 0.0],
    ];
    let text: Vec<String> = matrix.iter().flatten().map(f64::to_string).collect();
    let cases = [
        (
            format!(r#"type="matrix" values="{}""#, text.join(" ")),
            matrix,
        ),
        (format!(r#"values="{}""#, text.join(",")), matrix),
        (
            r#"type="saturate" values="0.35""#.to_owned(),
            saturate(0.35),
        ),
        (r#"type="saturate" values="2""#.to_owned(), saturate(2.0)),
        (r#"type="saturate""#.to_owned(), saturate(1.0)),
        (r#"type="hueRotate" values="70""#.to_owned(), hue(70.0)),
        (r#"type="hueRotate" values="-200""#.to_owned(), hue(-200.0)),
        (r#"type="hueRotate""#.to_owned(), hue(0.0)),
        (r#"type="luminanceToAlpha""#.to_owned(), luminance),
        ("".to_owned(), saturate(1.0)),
    ];
    let colors = [
        [255, 0, 0, 255],
        [30, 200, 90, 255],
        [0, 0, 255, 128],
        [250, 240, 10, 51],
        [0, 0, 0, 255],
        [255; 4],
    ];
    let bars: String = colors
        .iter()
        .enumerate()
        .map(|(at, [r, g, b, a])| format!(r#"<rect x="{}" width="16" height="100" fill="rgb({r},{g},{b})" fill-opacity="{}"/>"#, at * 16, f64::from(*a) / 255.0))
        .collect();
    let mut wrong = Vec::new();
    for (attributes, matrix) in &cases {
        let text = wrapped(&format!(
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB"><feColorMatrix {attributes}/></filter><g filter="url(#f)">{bars}</g>"#
        ));
        let image = render(attributes, text.as_bytes(), 1.0);
        for (at, color) in colors.iter().enumerate() {
            let [r, g, b, a] = color.map(|part: u8| f64::from(part) / 255.0);
            let want =
                matrix.map(|row| dot([row[0], row[1], row[2]], [r, g, b]) + row[3] * a + row[4]);
            let got = pixel(&image, at * 16 + 8, 50);
            if far(got, premultiplied(want)) > 3.0 {
                wrong.push(format!(
                    "{attributes}, {color:?}: {got:?}, not {:?}",
                    premultiplied(want)
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    for bad in [
        r#"values="1 2 3""#,
        r#"type="saturate" values="1 2""#,
        r#"type="hueRotate" values="x""#,
        r#"type="nonsense""#,
    ] {
        survives(bad, filtered(&format!("<feColorMatrix {bad}/>")).as_bytes());
    }
}

const MODES: [&str; 16] = [
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
];

/// Compositing and Blending 1, section 9: B(cb, cs).
fn blend(mode: &str, below: Vector, above: Vector) -> Vector {
    fn hard(b: f64, s: f64) -> f64 {
        if s <= 0.5 {
            b * 2.0 * s
        } else {
            screen(b, 2.0 * s - 1.0)
        }
    }
    fn screen(b: f64, s: f64) -> f64 {
        b + s - b * s
    }
    let lum = |[r, g, b]: Vector| 0.3 * r + 0.59 * g + 0.11 * b;
    let sat = |color: Vector| {
        color.iter().copied().fold(0.0, f64::max) - color.iter().copied().fold(1.0, f64::min)
    };
    let set_lum = |color: Vector, value: f64| {
        let add = value - lum(color);
        let color = color.map(|part| part + add);
        let l = lum(color);
        let low = color.iter().copied().fold(f64::INFINITY, f64::min);
        let high = color.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let color = if low < 0.0 {
            color.map(|part| l + (part - l) * l / (l - low))
        } else {
            color
        };
        if high > 1.0 {
            color.map(|part| l + (part - l) * (1.0 - l) / (high - l))
        } else {
            color
        }
    };
    let set_sat = |color: Vector, value: f64| {
        let low = color.iter().copied().fold(1.0, f64::min);
        let range = sat(color);
        color.map(|part| {
            if range > 0.0 {
                (part - low) * value / range
            } else {
                0.0
            }
        })
    };
    let each = |function: fn(f64, f64) -> f64| [0, 1, 2].map(|at| function(below[at], above[at]));
    match mode {
        "normal" => above,
        "multiply" => each(|b, s| b * s),
        "screen" => each(screen),
        "overlay" => each(|b, s| hard(s, b)),
        "darken" => each(f64::min),
        "lighten" => each(f64::max),
        "color-dodge" => each(|b, s| {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        "color-burn" => each(|b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        "hard-light" => each(hard),
        "soft-light" => each(|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        "difference" => each(|b, s| (b - s).abs()),
        "exclusion" => each(|b, s| b + s - 2.0 * b * s),
        "hue" => set_lum(set_sat(above, sat(below)), lum(below)),
        "saturation" => set_lum(set_sat(below, sat(above)), lum(below)),
        "color" => set_lum(above, lum(below)),
        "luminosity" => set_lum(below, lum(above)),
        other => panic!("{other}"),
    }
}

/// Section 5 of the same: blended, then source-over.
fn blended(mode: &str, below: [f64; 4], above: [f64; 4]) -> [f64; 4] {
    let [ab, sa] = [below[3], above[3]];
    let mixed = blend(
        mode,
        [below[0], below[1], below[2]],
        [above[0], above[1], above[2]],
    );
    let alpha = sa + ab * (1.0 - sa);
    let part =
        |at: usize| (1.0 - ab) * above[at] * sa + ab * sa * mixed[at] + (1.0 - sa) * ab * below[at];
    [alpha, part(0), part(1), part(2)].map(|value| value * 255.0)
}

/// 10 columns below, 10 rows above; every pair is one square of 10 x 10.
const PAIRS: [[u8; 4]; 10] = [
    [0, 0, 0, 255],
    [255, 255, 255, 255],
    [255, 0, 0, 255],
    [40, 200, 90, 255],
    [128, 128, 128, 255],
    [250, 240, 20, 128],
    [10, 60, 230, 77],
    [200, 60, 60, 204],
    [60, 30, 100, 255],
    [0, 0, 0, 0],
];

fn stripes(down: bool) -> String {
    let one = |(at, [r, g, b, a]): (usize, &[u8; 4])| {
        let place = if down {
            format!(r#"y="{}" width="100" height="10""#, at * 10)
        } else {
            format!(r#"x="{}" width="10" height="100""#, at * 10)
        };
        format!(
            r#"<rect {place} fill="rgb({r},{g},{b})" fill-opacity="{}"/>"#,
            f64::from(*a) / 255.0
        )
    };
    PAIRS.iter().enumerate().map(one).collect()
}

/// Whether `text` blends the rows of [`stripes`] onto the columns.
fn check_blend(name: &str, mode: &str, text: &str, wrong: &mut Vec<String>) {
    let image = render(name, text.as_bytes(), 1.0);
    let color = |pair: [u8; 4]| pair.map(|part| f64::from(part) / 255.0);
    for (row, &top) in PAIRS.iter().enumerate() {
        for (column, &bottom) in PAIRS.iter().enumerate() {
            let want = blended(mode, color(bottom), color(top));
            let got = pixel(&image, column * 10 + 5, row * 10 + 5);
            // Dodging and burning divide, which turns one step into several.
            let limit = if mode.starts_with("color-") { 5.0 } else { 3.0 };
            if far(got, want) > limit {
                wrong.push(format!(
                    "{name}: {top:?} on {bottom:?}: {got:?}, not {want:.1?}",
                ));
                return;
            }
        }
    }
}

#[test]
fn blend_modes_between_elements() {
    // SVG 2 takes 'mix-blend-mode' and 'isolation' from the
    // Compositing specification.
    let mut wrong = Vec::new();
    for mode in MODES {
        let text = wrapped(&format!(
            "{}<g style=\"mix-blend-mode:{mode}\">{}</g>",
            stripes(false),
            stripes(true)
        ));
        check_blend(&format!("mix-blend-mode {mode}"), mode, &text, &mut wrong);
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn blend_modes_in_filters() {
    // Section 15.9 has five; Filter Effects 1 has them all.
    let mut wrong = Vec::new();
    for mode in MODES {
        let floods: String = PAIRS
            .iter()
            .enumerate()
            .map(|(at, [r, g, b, a])| format!(r#"<feFlood y="{}" x="0" width="100" height="10" flood-color="rgb({r},{g},{b})" flood-opacity="{}" result="s{at}"/>"#, at * 10, f64::from(*a) / 255.0))
            .collect();
        let merge: String = (0..10)
            .map(|at| format!(r#"<feMergeNode in="s{at}"/>"#))
            .collect();
        let text = wrapped(&format!(
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB">{floods}<feMerge result="top">{merge}</feMerge><feBlend mode="{mode}" in="top" in2="SourceGraphic"/></filter><g filter="url(#f)">{}</g>"#,
            stripes(false)
        ));
        check_blend(&format!("feBlend {mode}"), mode, &text, &mut wrong);
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn isolation() {
    draw_all(&[
        // A group with opacity (or isolation, or a mode) keeps the blending of
        // its children to itself.
        (
            "blend with what is below the group",
            r#"<rect width="100" height="100" fill="yellow"/><g><rect width="50" height="100" fill="cyan" style="mix-blend-mode:multiply"/></g>"#,
            "25,50 #00ff00; 75,50 #ffff00",
        ),
        (
            "blend isolated",
            r#"<rect width="100" height="100" fill="yellow"/><g style="isolation:isolate"><rect width="50" height="100" fill="cyan" style="mix-blend-mode:multiply"/></g>"#,
            "25,50 #00ffff; 75,50 #ffff00",
        ),
        (
            "blend isolated by a transparent group",
            r#"<rect width="100" height="100" fill="yellow"/><g opacity="0.5"><rect width="50" height="100" fill="cyan" style="mix-blend-mode:multiply"/></g>"#,
            "25,50 #80ff80; 75,50 #ffff00",
        ),
        // Opacity applies before blending.
        (
            "blend with opacity",
            r#"<rect width="100" height="100" fill="yellow"/><rect width="50" height="100" fill="cyan" style="mix-blend-mode:multiply" opacity="0.5"/>"#,
            "25,50 #80ff00; 75,50 #ffff00",
        ),
        (
            "blend unknown",
            r#"<rect width="100" height="100" fill="yellow"/><rect width="50" height="100" fill="cyan" style="mix-blend-mode:nonsense"/>"#,
            "25,50 #00ffff",
        ),
        // Clipped, then blended.
        (
            "blend clipped",
            r#"<clipPath id="c"><rect width="50" height="50"/></clipPath><rect width="100" height="100" fill="yellow"/><rect width="100" height="100" fill="cyan" clip-path="url(#c)" style="mix-blend-mode:multiply"/>"#,
            "25,25 #00ff00; 75,25 #ffff00; 25,75 #ffff00",
        ),
    ]);
}

/// The integral of a Gaussian with this deviation up to `x`.
fn gaussian(x: f64, deviation: f64) -> f64 {
    // Simpson's rule; smooth enough for hundredths of a per cent.
    let (from, steps) = (-6.0 * deviation, 400);
    if x <= from {
        return 0.0;
    }
    let step = (x - from) / f64::from(steps);
    let density =
        |x: f64| (-x * x / (2.0 * deviation * deviation)).exp() / (deviation * (2.0 * PI).sqrt());
    let sum: f64 = (0..=steps)
        .map(|at| {
            let weight = if at == 0 || at == steps {
                1.0
            } else if at % 2 == 1 {
                4.0
            } else {
                2.0
            };
            weight * density(from + f64::from(at) * step)
        })
        .sum();
    sum * step / 3.0
}

#[test]
fn blurs() {
    // Section 15.17. Three box blurs are within "approximately 3%" of the
    // Gaussian for deviations of 2 or more, so 4 % are allowed here.
    let mut wrong = Vec::new();
    for (across, down) in [
        (2.0, 2.0),
        (3.5, 3.5),
        (5.0, 5.0),
        (8.0, 8.0),
        (12.0, 12.0),
        (6.0, 0.0),
        (0.0, 6.0),
        (3.0, 9.0),
        (1.0, 1.0),
        (0.5, 0.5),
    ] {
        for scale in [1.0, 3.0] {
            let text = filtered(&format!(
                r#"<feGaussianBlur stdDeviation="{across} {down}"/>"#
            ));
            let name = format!("blur {across} {down} at {scale}");
            let image = render(&name, text.as_bytes(), scale as f32);
            // Of the square from 20 to 60.
            let part = |at: f64, deviation: f64| {
                if deviation == 0.0 {
                    f64::from((20.0..60.0).contains(&at))
                } else {
                    gaussian(at - 20.0, deviation) - gaussian(at - 60.0, deviation)
                }
            };
            let mut worst = (0.0, String::new());
            for y in (1..100).step_by(6) {
                for x in (1..100).step_by(2) {
                    let (column, row) = ((x as f64 * scale) as usize, (y as f64 * scale) as usize);
                    let middle = |at: usize| (at as f64 + 0.5) / scale;
                    let want = 255.0 * part(middle(column), across) * part(middle(row), down);
                    let [a, r, g, b] = pixel(&image, column, row);
                    let off = (a - want).abs().max((a - r).abs()).max(g).max(b);
                    if off > worst.0 {
                        worst = (off, format!("at ({x}, {y}): {a}, not {want:.1}"));
                    }
                }
            }
            // Below 2 the boxes are too coarse for a promise at own size.
            let limit = if across.max(down) * scale < 2.0 {
                26.0
            } else {
                10.5
            };
            if worst.0 > limit {
                wrong.push(format!("{name}: off by {:.1} {}", worst.0, worst.1));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    for bad in ["-1", "x", "1e9", "3 -1", "1 2 3", ""] {
        survives(
            bad,
            filtered(&format!(r#"<feGaussianBlur stdDeviation="{bad}"/>"#)).as_bytes(),
        );
    }
}

#[test]
fn primitives_at_their_limits() {
    let all = "22,22 #ff0000; 57,57 #ff0000; 17,40 none; 63,40 none";
    filters(&[
        // 15.16 to 15.25: 0 and negative values, and defaults.
        ("offset by default", "<feOffset/>", all),
        (
            "offset by half its place",
            r#"<feOffset dx="-30" dy="-30"/>"#,
            "2,2 #ff0000; 27,27 #ff0000; 33,10 none",
        ),
        (
            "offset out of sight",
            r#"<feOffset dx="1000"/>"#,
            "40,40 none; 97,40 none",
        ),
        (
            "dilate beyond the region",
            r#"<feMorphology operator="dilate" radius="200"/>"#,
            "2,2 #ff0000; 97,97 #ff0000",
        ),
        (
            "erode everything",
            r#"<feMorphology radius="25"/>"#,
            "40,40 none; 22,22 none",
        ),
        (
            "erode on one axis",
            r#"<feMorphology radius="10 1"/>"#,
            "32,40 #ff0000; 27,40 none; 40,23 #ff0000; 40,57 #ff0000",
        ),
        ("merge nothing", "<feMerge/>", "40,40 none"),
        (
            "merge the last result",
            "<feMerge><feMergeNode/></feMerge>",
            all,
        ),
        (
            "composite over",
            r#"<feFlood x="0" y="0" width="40" height="100" flood-color="blue" result="b"/><feComposite in="SourceGraphic" in2="b"/>"#,
            "10,40 #0000ff; 30,40 #ff0000; 50,40 #ff0000; 80,40 none",
        ),
        (
            "composite arithmetic with all four",
            r#"<feFlood flood-color="blue" flood-opacity="0.5"/><feComposite operator="arithmetic" k1="1" k2="0.25" k3="0.5" k4="0.125" in2="SourceGraphic"/>"#,
            // Alpha: .5 * 1 + .25 * .5 + .5 + .125 = 1.25, so 1. Red: .5 + .125.
            // Blue: .25 * .5 + .125. Outside: alpha .125 + .125, blue the same.
            "40,40 #a02040; 80,80 #8080ff40",
        ),
        (
            "composite lighter",
            r#"<feFlood x="0" y="0" width="40" height="100" flood-color="blue" flood-opacity="0.5"/><feComposite operator="lighter" in2="SourceGraphic"/>"#,
            "10,40 #0000ff80; 30,40 #ff0080; 50,40 #ff0000",
        ),
        (
            "flood by default",
            "<feFlood/>",
            "5,5 #000000; 95,95 #000000",
        ),
        (
            "flood in the current colour",
            r#"<feFlood color="lime" flood-color="currentColor"/>"#,
            "5,5 #00ff00",
        ),
        (
            "drop shadow by default",
            "<feDropShadow/>",
            "40,40 #ff0000; 90,90 none",
        ),
        (
            "drop shadow with an opacity",
            r#"<feDropShadow dx="30" dy="0" stdDeviation="0" flood-color="blue" flood-opacity="0.5"/>"#,
            "40,40 #ff0000; 80,40 #0000ff80",
        ),
        // A tile that starts before the region, and one of no size.
        (
            "tile from the middle",
            r#"<feFlood x="40" y="40" width="10" height="20" flood-color="blue" result="c"/><feOffset in="c" x="40" y="40" width="20" height="20"/><feTile/>"#,
            "5,5 #0000ff; 15,5 none; 45,95 #0000ff; 85,65 #0000ff; 95,65 none",
        ),
        // 'in' that names nothing means the previous result, or the source.
        ("unknown input", r#"<feOffset in="nothing" dx="0"/>"#, all),
        (
            "unknown second input",
            r#"<feFlood flood-color="blue" result="a"/><feOffset in="SourceGraphic"/><feOffset in="later"/>"#,
            all,
        ),
        (
            "latest of equal names",
            r#"<feFlood flood-color="blue" result="a"/><feFlood flood-color="lime" result="a"/><feMerge><feMergeNode in="a"/></feMerge>"#,
            "40,40 #00ff00",
        ),
    ]);
    for bad in [
        r#"<feMorphology radius="-1"/>"#,
        r#"<feMorphology radius="1e9" operator="dilate"/>"#,
        r#"<feMorphology radius="x"/>"#,
        r#"<feOffset dx="1e30" dy="-1e30"/>"#,
        r#"<feFlood width="0" height="-1"/>"#,
        r#"<feFlood x="1e30"/>"#,
        r#"<feTile width="0"/>"#,
        "<feNonsense/>",
        r#"<feComposite operator="x" in2="y"/>"#,
        "<feImage/>",
        r##"<feImage xlink:href="#f"/>"##,
        "<feBlend/>",
        "<feComposite/>",
        "<feDisplacementMap/>",
        "<feMergeNode/>",
        "<feFuncR/>",
        "<fePointLight/>",
    ] {
        survives(bad, filtered(bad).as_bytes());
    }
}

#[test]
fn filter_images() {
    // Section 15.18: a picture, fitted into the subregion, or an element.
    let png = format!("data:image/png;base64,{}", base64(&small_png()));
    filters(&[
        (
            "image",
            &format!(r#"<feImage x="10" y="10" width="40" height="80" xlink:href="{png}"/>"#),
            "12,32 #ff0000; 47,47 #ff0000; 30,67 #00ff00; 30,27 none; 30,73 none; 55,50 none",
        ),
        (
            "image stretched",
            &format!(
                r#"<feImage x="0" y="0" width="100" height="50" preserveAspectRatio="none" href="{png}"/>"#
            ),
            "3,3 #ff0000; 97,47 #00ff00; 50,55 none",
        ),
        (
            "image cut",
            &format!(
                r#"<feImage x="0" y="0" width="100" height="50" preserveAspectRatio="xMidYMin slice" href="{png}"/>"#
            ),
            "3,3 #ff0000; 97,45 #ff0000; 50,55 none",
        ),
        (
            "image of another file",
            r#"<feImage href="other.png"/>"#,
            "40,40 none; 80,80 none",
        ),
    ]);
}

#[test]
fn filter_units_and_regions() {
    draw_all(&[
        // Box units: numbers are fractions of the box.
        (
            "filter primitive units",
            r#"<filter id="f" x="-1" y="-1" width="4" height="4" primitiveUnits="objectBoundingBox"><feOffset dx="0.5" dy="1"/></filter><rect x="20" y="20" width="40" height="20" fill="red" filter="url(#f)"/>"#,
            "42,42 #ff0000; 77,57 #ff0000; 30,30 none; 80,50 none",
        ),
        (
            "filter primitive region in box units",
            r#"<filter id="f" primitiveUnits="objectBoundingBox"><feFlood x="0.25" y="0.5" width="0.5" height="0.5" flood-color="blue"/></filter><rect x="20" y="20" width="40" height="40" fill="red" filter="url(#f)"/>"#,
            "32,42 #0000ff; 48,58 #0000ff; 27,50 none; 40,37 none",
        ),
        // Percentages of the box, or of the viewport.
        (
            "filter region in per cent",
            r#"<filter id="f" x="0%" y="50%" width="50%" height="50%"><feFlood flood-color="blue"/></filter><rect x="20" y="20" width="40" height="40" filter="url(#f)"/>"#,
            "22,42 #0000ff; 38,58 #0000ff; 42,50 none; 30,37 none",
        ),
        (
            "filter region of the viewport",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="10%" y="10%" width="50%" height="80%"><feFlood flood-color="blue"/></filter><rect x="20" y="20" width="10" height="10" filter="url(#f)"/>"#,
            "12,12 #0000ff; 58,88 #0000ff; 62,50 none; 7,50 none",
        ),
        // "A value of zero disables rendering of the referencing element".
        (
            "filter region of no size",
            r#"<filter id="f" width="0" height="0"><feFlood flood-color="blue"/></filter><rect width="50" height="50" fill="red" filter="url(#f)"/><rect x="50" y="50" width="50" height="50" fill="lime"/>"#,
            "25,25 none; 75,75 #00ff00",
        ),
        // A filter takes over what it lacks from another it refers to.
        (
            "filter over scaled content",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="50" height="50"><feOffset dx="10" dy="5"/></filter><g transform="scale(2)"><rect width="10" height="10" fill="red" filter="url(#f)"/></g>"#,
            "22,12 #ff0000; 37,27 #ff0000; 17,20 none; 43,20 none; 30,33 none",
        ),
        // The effect turns with the element.
        (
            "filter over turned content",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="-100" y="-100" width="200" height="200"><feOffset dx="30"/></filter><g transform="translate(50 10) rotate(90)"><rect width="20" height="20" fill="red" filter="url(#f)"/></g>"#,
            "32,42 #ff0000; 48,58 #ff0000; 40,30 none; 60,50 none",
        ),
        (
            "filter over content turned by 45 degrees",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="-100" y="-100" width="200" height="200"><feOffset dx="40"/></filter><g transform="translate(30 10) rotate(45)"><rect y="-10" width="20" height="20" fill="red" filter="url(#f)"/></g>"#,
            "65,45 #ff0000; 65,35 #ff0000; 37,17 none; 90,70 none",
        ),
        // Filter first, then clip, mask, opacity (SVG 2, 3.7).
        (
            "filter before the clip",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feOffset dx="50"/></filter><clipPath id="c"><rect x="50" width="50" height="50"/></clipPath><rect width="50" height="100" fill="red" filter="url(#f)" clip-path="url(#c)" opacity="0.5"/>"#,
            "75,25 #ff000080; 25,25 none; 75,75 none",
        ),
        (
            "filter in a filter",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feOffset dx="25"/></filter><g filter="url(#f)"><rect width="25" height="100" fill="red" filter="url(#f)"/></g>"#,
            "62,50 #ff0000; 37,50 none; 12,50 none",
        ),
        (
            "filter none",
            r#"<rect width="50" height="50" fill="red" filter="none"/>"#,
            "25,25 #ff0000",
        ),
        // Default subregion of a flood is the whole region, that of the
        // others too; the filter region cuts off everything.
        (
            "filter cut by its region",
            r#"<filter id="f" x="0" y="0" width="1" height="1"><feOffset dx="20"/></filter><rect x="20" y="20" width="40" height="40" fill="red" filter="url(#f)"/>"#,
            "42,40 #ff0000; 58,40 #ff0000; 63,40 none; 37,40 none",
        ),
    ]);
}

#[test]
fn filter_functions() {
    // Filter Effects 1, section 6: shorthands, in sRGB; a list applies in order.
    let gray = |level: u8| format!("#{level:02x}{level:02x}{level:02x}");
    let half = gray(128);
    let cases = [
        ("brightness(0.5)", "#800000".to_owned()),
        ("brightness(50%)", "#800000".to_owned()),
        ("brightness(0)", "#000000".to_owned()),
        ("contrast(0)", half),
        ("contrast(1)", "#ff0000".to_owned()),
        ("grayscale(1)", "#363636".to_owned()),
        ("grayscale(100%)", "#363636".to_owned()),
        ("grayscale()", "#363636".to_owned()),
        // 0.2126 + 0.7874 / 2 and 0.2126 / 2.
        ("grayscale(0.5)", "#9b1b1b".to_owned()),
        ("saturate(0)", "#363636".to_owned()),
        ("sepia(1)", "#645945".to_owned()),
        ("invert(1)", "#00ffff".to_owned()),
        ("invert(50%)", "#808080".to_owned()),
        ("opacity(0.5)", "#ff000080".to_owned()),
        ("opacity(50%)", "#ff000080".to_owned()),
        ("hue-rotate(180deg)", "#006d6d".to_owned()),
        ("hue-rotate(0.5turn)", "#006d6d".to_owned()),
        ("hue-rotate(200grad)", "#006d6d".to_owned()),
        ("hue-rotate(3.14159rad)", "#006d6d".to_owned()),
        ("hue-rotate(0)", "#ff0000".to_owned()),
        ("invert(1) brightness(0.5)", "#008080".to_owned()),
        ("brightness(0.5) invert(1)", "#80ffff".to_owned()),
    ];
    let mut wrong = Vec::new();
    for (value, color) in cases {
        for body in [
            format!(r#"<rect x="20" y="20" width="40" height="40" fill="red" filter="{value}"/>"#),
            format!(
                r#"<rect x="20" y="20" width="40" height="40" fill="red" style="filter: {value}"/>"#
            ),
        ] {
            let name = format!("filter {value}");
            let probes = format!("40,40 {color}; 80,80 none; 22,22 {color}");
            let result = std::panic::catch_unwind(|| {
                whole_within(&name, &wrapped(&body), (100, 100), &probes, 3)
            });
            if let Err(panic) = result {
                wrong.push(panic.downcast_ref::<String>().cloned().unwrap_or(name));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    let rect = |filter: &str| {
        format!(
            r#"<rect x="20" y="20" width="30" height="30" fill="red" style="filter:{filter}"/>"#
        )
    };
    draw_all(&[
        (
            "filter function shadow",
            &rect("drop-shadow(30px 40px 0 blue)"),
            "35,35 #ff0000; 52,62 #0000ff; 78,88 #0000ff; 60,35 none",
        ),
        (
            "filter function shadow colour first",
            &rect("drop-shadow(lime 30px 40px)"),
            "35,35 #ff0000; 52,62 #00ff00; 78,88 #00ff00",
        ),
        (
            "filter function blur",
            &rect("blur(0px)"),
            "22,22 #ff0000; 48,48 #ff0000; 53,40 none",
        ),
        // A blur spreads: half is left at the edge, and some beyond.
        (
            "filter function and reference",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feOffset dx="40"/></filter><rect x="20" y="20" width="30" height="30" fill="red" style="filter:url(#f) invert(1)"/>"#,
            "62,22 #00ffff; 88,48 #00ffff; 35,35 none",
        ),
    ]);
    // A real blur, at a point of its edge and past it.
    let image = render("blur function", wrapped(&rect("blur(5px)")).as_bytes(), 1.0);
    for (x, want) in [
        (20, gaussian(0.5, 5.0)),
        (15, gaussian(-4.5, 5.0)),
        (10, gaussian(-9.5, 5.0)),
    ] {
        let want = want * 255.0;
        let got = pixel(&image, x, 35)[0];
        assert!(
            (got - want).abs() < 11.0,
            "blur(5px) at {x}: {got}, not {want}"
        );
    }
    for bad in [
        "blur(-1px)",
        "blur(x)",
        "nonsense(1)",
        "drop-shadow()",
        "hue-rotate(5)",
        "blur(",
        "url(#none)",
        "brightness(-1)",
        "blur(1e30px)",
        "drop-shadow(1e30px 0)",
    ] {
        survives(bad, wrapped(&rect(bad)).as_bytes());
    }
}

#[test]
fn masks_and_light() {
    draw_all(&[
        // SVG 2 (CSS Masking 1): the alpha alone.
        (
            "mask type alpha",
            r#"<mask id="m" mask-type="alpha" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="50" height="100" fill="black"/><rect x="50" width="25" height="100" fill-opacity="0.5"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "25,50 #ff0000; 62,50 #ff000080; 87,50 none",
        ),
        (
            "mask type by style",
            r#"<mask id="m" style="mask-type:alpha" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="50" height="100" fill="black"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "25,50 #ff0000; 75,50 none",
        ),
        // 14.4 with 'color-interpolation': the luminance of #bc is one half.
        (
            "mask in linear light",
            r##"<mask id="m" color-interpolation="linearRGB" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="100" height="100" fill="#bcbcbc"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"##,
            "50,50 #ff000080",
        ),
        // A mask may have a mask, and so may its children.
        (
            "mask on a mask",
            r#"<mask id="a" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="50" height="100" fill="white"/></mask><mask id="m" mask="url(#a)" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="100" height="50" fill="white"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "25,25 #ff0000; 75,25 none; 25,75 none",
        ),
        (
            "mask in a mask",
            r#"<mask id="a" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="50" height="100" fill="white"/></mask><mask id="m" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="100" height="50" fill="white" mask="url(#a)"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "25,25 #ff0000; 75,25 none; 25,75 none",
        ),
        (
            "mask with a clip",
            r#"<clipPath id="a"><rect width="50" height="100"/></clipPath><mask id="m" clip-path="url(#a)" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="100" height="50" fill="white"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "25,25 #ff0000; 75,25 none; 25,75 none",
        ),
        // Two half opaque layers in it add up as pictures do: 0.75.
        (
            "mask of layers",
            r#"<mask id="m" maskUnits="userSpaceOnUse" width="100" height="100"><g fill="white" fill-opacity="0.5"><rect width="100" height="100"/><rect width="50" height="100"/></g></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "25,50 #ff0000bf; 75,50 #ff000080",
        ),
        (
            "mask moved with the element",
            r#"<mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="20" height="20"><rect width="100" height="100" fill="white"/></mask><g transform="translate(30 30) scale(2)" mask="url(#m)"><rect x="-10" y="-10" width="100" height="100" fill="red"/></g>"#,
            "32,32 #ff0000; 68,68 #ff0000; 27,50 none; 73,50 none",
        ),
        (
            "mask none",
            r#"<rect width="100" height="100" fill="red" mask="none"/>"#,
            "50,50 #ff0000",
        ),
        (
            "mask region of no size",
            r#"<mask id="m" width="0"><rect width="100" height="100" fill="white"/></mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "50,50 none",
        ),
    ]);
}
