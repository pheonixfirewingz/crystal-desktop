//! SVG 1.1 (second edition), with the parts of SVG 2 that files use, and SVGZ.
//! Section numbers without a mark are those of SVG 1.1.
//!
//! Neither specification says how edges are smoothed, and a drawing may be
//! shown at any size. So these tests look at points well inside the shapes,
//! given in the drawing's own units, and at the proportions of the picture. The
//! colours are worked out by hand; `tests/data/crosscheck_svg.py` has two other
//! renderers, librsvg and resvg, confirm them.

use std::path::PathBuf;

use crystal_image::{ArgbImage, PictureFormat, decode_svg, svg_size};

use crate::common::*;
use crate::png_apng::{RGBA, ihdr, png, png_chunk, zlib};

/// The colour names of section 4.4.
const NAMES: &str = "\
    aliceblue:f0f8ff antiquewhite:faebd7 aqua:00ffff aquamarine:7fffd4 azure:f0ffff \
    beige:f5f5dc bisque:ffe4c4 black:000000 blanchedalmond:ffebcd blue:0000ff \
    blueviolet:8a2be2 brown:a52a2a burlywood:deb887 cadetblue:5f9ea0 chartreuse:7fff00 \
    chocolate:d2691e coral:ff7f50 cornflowerblue:6495ed cornsilk:fff8dc crimson:dc143c \
    cyan:00ffff darkblue:00008b darkcyan:008b8b darkgoldenrod:b8860b darkgray:a9a9a9 \
    darkgreen:006400 darkgrey:a9a9a9 darkkhaki:bdb76b darkmagenta:8b008b \
    darkolivegreen:556b2f darkorange:ff8c00 darkorchid:9932cc darkred:8b0000 \
    darksalmon:e9967a darkseagreen:8fbc8f darkslateblue:483d8b darkslategray:2f4f4f \
    darkslategrey:2f4f4f darkturquoise:00ced1 darkviolet:9400d3 deeppink:ff1493 \
    deepskyblue:00bfff dimgray:696969 dimgrey:696969 dodgerblue:1e90ff firebrick:b22222 \
    floralwhite:fffaf0 forestgreen:228b22 fuchsia:ff00ff gainsboro:dcdcdc \
    ghostwhite:f8f8ff gold:ffd700 goldenrod:daa520 gray:808080 green:008000 \
    greenyellow:adff2f grey:808080 honeydew:f0fff0 hotpink:ff69b4 indianred:cd5c5c \
    indigo:4b0082 ivory:fffff0 khaki:f0e68c lavender:e6e6fa lavenderblush:fff0f5 \
    lawngreen:7cfc00 lemonchiffon:fffacd lightblue:add8e6 lightcoral:f08080 \
    lightcyan:e0ffff lightgoldenrodyellow:fafad2 lightgray:d3d3d3 lightgreen:90ee90 \
    lightgrey:d3d3d3 lightpink:ffb6c1 lightsalmon:ffa07a lightseagreen:20b2aa \
    lightskyblue:87cefa lightslategray:778899 lightslategrey:778899 lightsteelblue:b0c4de \
    lightyellow:ffffe0 lime:00ff00 limegreen:32cd32 linen:faf0e6 magenta:ff00ff \
    maroon:800000 mediumaquamarine:66cdaa mediumblue:0000cd mediumorchid:ba55d3 \
    mediumpurple:9370db mediumseagreen:3cb371 mediumslateblue:7b68ee \
    mediumspringgreen:00fa9a mediumturquoise:48d1cc mediumvioletred:c71585 \
    midnightblue:191970 mintcream:f5fffa mistyrose:ffe4e1 moccasin:ffe4b5 \
    navajowhite:ffdead navy:000080 oldlace:fdf5e6 olive:808000 olivedrab:6b8e23 \
    orange:ffa500 orangered:ff4500 orchid:da70d6 palegoldenrod:eee8aa palegreen:98fb98 \
    paleturquoise:afeeee palevioletred:db7093 papayawhip:ffefd5 peachpuff:ffdab9 \
    peru:cd853f pink:ffc0cb plum:dda0dd powderblue:b0e0e6 purple:800080 red:ff0000 \
    rosybrown:bc8f8f royalblue:4169e1 saddlebrown:8b4513 salmon:fa8072 sandybrown:f4a460 \
    seagreen:2e8b57 seashell:fff5ee sienna:a0522d silver:c0c0c0 skyblue:87ceeb \
    slateblue:6a5acd slategray:708090 slategrey:708090 snow:fffafa springgreen:00ff7f \
    steelblue:4682b4 tan:d2b48c teal:008080 thistle:d8bfd8 tomato:ff6347 turquoise:40e0d0 \
    violet:ee82ee wheat:f5deb3 white:ffffff whitesmoke:f5f5f5 yellow:ffff00 \
    yellowgreen:9acd32";

/// `10,20 #ff0000; 30,40 none`: points and their colours. Eight digits have
/// the alpha last; `none` is fully transparent.
fn parse_probes(probes: &str) -> Vec<(f64, f64, [u8; 4])> {
    let probe = |probe: &str| {
        let (place, color) = probe.trim().split_once(' ').unwrap();
        let (x, y) = place.split_once(',').unwrap();
        let color = match color.trim() {
            "none" => [0; 4],
            hex => {
                let value = u32::from_str_radix(&hex[1..], 16).unwrap();
                let value = if hex.len() == 7 {
                    value << 8 | 0xff
                } else {
                    value
                };
                value.to_be_bytes()
            }
        };
        (x.parse().unwrap(), y.parse().unwrap(), color)
    };
    probes
        .split(';')
        .filter(|part| !part.trim().is_empty())
        .map(probe)
        .collect()
}

/// Compares a picture of a `width` x `height` drawing at the points.
#[track_caller]
pub fn compare(
    name: &str,
    image: &ArgbImage,
    (width, height): (u32, u32),
    probes: &str,
    tolerance: u8,
) {
    let (across, down) = (f64::from(image.width), f64::from(image.height));
    let (w, h) = (f64::from(width), f64::from(height));
    // The same proportions, to the nearest pixel.
    assert!(
        (across / w * h - down).abs() <= (h / w).max(1.0) + 0.01,
        "{name}: {}x{} for a drawing of {width}x{height}",
        image.width,
        image.height
    );
    let mut wrong = Vec::new();
    for (x, y, color) in parse_probes(probes) {
        let column = ((x * across / w) as u32).min(image.width - 1);
        let row = ((y * down / h) as u32).min(image.height - 1);
        let got = image.pixels[(row * image.width + column) as usize];
        let want = premultiply(color);
        let near = got
            .to_be_bytes()
            .iter()
            .zip(want.to_be_bytes())
            .all(|(&a, b)| a.abs_diff(b) <= tolerance);
        if !near {
            wrong.push(format!("at ({x}, {y}): expected {want:08x}, got {got:08x}"));
        }
    }
    assert!(wrong.is_empty(), "{name}:\n  {}", wrong.join("\n  "));
}

/// Writes the drawing for `crosscheck_svg.py`, which then takes the place of
/// the comparison.
fn dump(name: &str, text: &str, (width, height): (u32, u32), probes: &str, tolerance: u8) -> bool {
    if let Some(directory) = std::env::var_os("CRYSTAL_IMAGE_SPEC_DUMP").map(PathBuf::from) {
        let name = name.replace([' ', '/'], "_");
        std::fs::write(directory.join(format!("{name}.svg")), text).unwrap();
        let mut lines = format!("{width} {height} {tolerance}\n");
        for (x, y, [r, g, b, a]) in parse_probes(probes) {
            lines += &format!("{x} {y} {r} {g} {b} {a}\n");
        }
        std::fs::write(directory.join(format!("{name}.probes")), lines).unwrap();
        return true;
    }
    false
}

/// The drawing by another program, to check these tests themselves: the name
/// of `rsvg-convert`, or of the program built from `data/tools/resvg_ref.rs`.
fn other_renderer(program: &std::ffi::OsStr, name: &str, bytes: &[u8], scale: f32) -> ArgbImage {
    static NUMBER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!("crystal-image-{}-{number}", std::process::id()));
    let (file, out) = (base.with_extension("svg"), base.with_extension("png"));
    std::fs::write(&file, bytes).unwrap();
    let mut command = std::process::Command::new(program);
    if program.to_string_lossy().ends_with("rsvg-convert") {
        command
            .arg("-z")
            .arg(scale.to_string())
            .arg(&file)
            .arg("-o")
            .arg(&out);
    } else {
        command.arg(&file).arg(&out).arg(scale.to_string());
    }
    let done = command.output().unwrap();
    let picture = std::fs::read(&out);
    std::fs::remove_file(&file).unwrap();
    let picture = picture.unwrap_or_else(|_| panic!("{name}: refused by the other: {done:?}"));
    std::fs::remove_file(&out).unwrap();
    crystal_image::decode_png(std::io::Cursor::new(picture)).unwrap()
}

/// Draws a file at `scale` times its own size.
#[track_caller]
pub fn render(name: &str, bytes: &[u8], scale: f32) -> ArgbImage {
    if let Some(program) = std::env::var_os("CRYSTAL_IMAGE_SPEC_RENDERER") {
        return other_renderer(&program, name, bytes, scale);
    }
    decode_svg(bytes, |_| scale, MAX_PIXELS)
        .unwrap_or_else(|error| panic!("{name}: valid drawing refused: {error}"))
}

/// Broken drawings may be refused or drawn in part; they must only not panic.
#[track_caller]
pub fn survives(name: &str, bytes: &[u8]) {
    let _ = svg_size(bytes);
    if let Ok(image) = decode_svg(bytes, |_| 1.0, MAX_PIXELS) {
        let size = image.width as usize * image.height as usize;
        assert_eq!(image.pixels.len(), size, "{name}");
        assert!(size <= MAX_PIXELS, "{name}");
    }
}

#[track_caller]
fn refused(name: &str, bytes: &[u8]) {
    let result = decode_svg(bytes, |_| 1.0, MAX_PIXELS);
    assert!(result.is_err(), "{name}: not a drawing");
}

/// A whole file.
#[track_caller]
pub fn whole_within(name: &str, text: &str, size: (u32, u32), probes: &str, tolerance: u8) {
    if dump(name, text, size, probes, tolerance) {
        return;
    }
    // At its own size and enlarged, which must not change where things are.
    for scale in [1.0, 3.0] {
        let image = render(name, text.as_bytes(), scale);
        let wanted = (size.0 as f32 * scale, size.1 as f32 * scale);
        let near = |got: u32, want: f32| (got as f32 - want).abs() <= 1.0;
        assert!(
            near(image.width, wanted.0) && near(image.height, wanted.1),
            "{name}: {}x{} instead of {wanted:?}",
            image.width,
            image.height
        );
        compare(name, &image, size, probes, tolerance);
    }
    let (width, height) = svg_size(text.as_bytes()).unwrap();
    assert!(
        (width - size.0 as f32).abs() < 0.01 && (height - size.1 as f32).abs() < 0.01,
        "{name}: says it is {width}x{height}"
    );
}

#[track_caller]
pub fn whole(name: &str, text: &str, size: (u32, u32), probes: &str) {
    whole_within(name, text, size, probes, 2);
}

pub fn wrapped(body: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
         width=\"100\" height=\"100\">{body}</svg>"
    )
}

/// The content of a drawing of 100 x 100 units.
#[track_caller]
pub fn draw(name: &str, body: &str, probes: &str) {
    whole(name, &wrapped(body), (100, 100), probes);
}

/// Drawings of which each that is wrong is reported, once all are done.
#[derive(Default)]
pub struct Cases {
    count: usize,
    wrong: Vec<String>,
}

impl Cases {
    pub fn draw(&mut self, name: &str, body: &str, probes: &str) {
        self.whole(name, &wrapped(body), (100, 100), probes, 2);
    }

    pub fn whole(&mut self, name: &str, text: &str, size: (u32, u32), probes: &str, within: u8) {
        self.count += 1;
        let result = std::panic::catch_unwind(|| whole_within(name, text, size, probes, within));
        if let Err(panic) = result {
            let message = panic.downcast_ref::<String>().cloned();
            self.wrong.push(message.unwrap_or_else(|| name.to_owned()));
        }
    }
}

impl Drop for Cases {
    fn drop(&mut self) {
        if !std::thread::panicking() && !self.wrong.is_empty() {
            let count = self.wrong.len();
            panic!(
                "{count} of {} wrong:\n{}",
                self.count,
                self.wrong.join("\n")
            );
        }
    }
}

/// Several drawings; each is reported, not only the first that is wrong.
#[track_caller]
pub fn draw_all(cases: &[(&str, &str, &str)]) {
    let mut all = Cases::default();
    for (name, body, probes) in cases {
        all.draw(name, body, probes);
    }
}

#[test]
fn basic_shapes() {
    // Chapter 9.
    draw_all(&[
        (
            "rect",
            r#"<rect x="10" y="20" width="50" height="30" fill="red"/>"#,
            "12,22 #ff0000; 57,47 #ff0000; 7,30 none; 63,30 none; 30,17 none; 30,53 none",
        ),
        // "If the attribute is not specified, the effect is as if a value of
        // "0" were specified", and fill is black.
        (
            "rect defaults",
            r#"<rect width="50" height="30"/>"#,
            "2,2 #000000; 47,27 #000000; 53,10 none; 10,33 none",
        ),
        // 9.2: "A value of zero disables rendering of the element."
        (
            "empty shapes",
            r#"<g stroke="red" stroke-width="10"><rect x="40" y="40" width="0" height="20"/>
            <rect x="40" y="40" width="20" height="0"/><circle cx="50" cy="50" r="0"/>
            <ellipse cx="50" cy="50" rx="0" ry="20"/><polygon points=""/><path d=""/></g>"#,
            "50,50 none; 40,50 none; 50,40 none; 41,41 none",
        ),
        // Round corners: with radii 20, the corner lies outside the ellipse.
        (
            "rect rounded",
            r#"<rect x="10" y="10" width="80" height="80" rx="20" ry="30" fill="blue"/>"#,
            "12,14 none; 12,50 #0000ff; 50,12 #0000ff; 18,24 #0000ff; 88,86 none; 87,50 #0000ff",
        ),
        // "If ... rx ... but not ry, then set ry equal to rx"; and radii of
        // more than half the side are taken as half.
        (
            "rect one radius",
            r#"<rect x="10" y="10" width="80" height="40" ry="20" fill="lime"/>
            <rect x="10" y="60" width="80" height="30" rx="500" ry="15" fill="red"/>"#,
            "13,13 none; 87,47 none; 12,30 #00ff00; 50,13 #00ff00; 13,63 none; 20,63 none; 12,75 #ff0000; 50,63 #ff0000",
        ),
        (
            "circle",
            r#"<circle cx="50" cy="50" r="30" fill="green"/>"#,
            "50,50 #008000; 50,23 #008000; 23,50 #008000; 70,70 #008000; 73,73 none; 50,17 none; 83,50 none",
        ),
        (
            "circle defaults",
            r#"<circle r="30" fill="green"/>"#,
            "2,2 #008000; 20,20 #008000; 23,23 none",
        ),
        (
            "ellipse",
            r#"<ellipse cx="50" cy="40" rx="40" ry="20" fill="purple"/>"#,
            "13,40 #800080; 87,40 #800080; 50,23 #800080; 50,57 #800080; 20,55 none; 50,63 none",
        ),
        // 9.5: a line has no inside.
        (
            "line",
            r#"<line x1="10" y1="10" x2="10" y2="90" fill="red" stroke="blue" stroke-width="10"/>
            <line x1="30" y1="20" x2="90" y2="80" fill="red"/>"#,
            "10,12 #0000ff; 6,50 #0000ff; 14,88 #0000ff; 10,7 none; 10,93 none; 18,50 none; 60,50 none",
        ),
        // 9.6 and 9.7: filled alike; only the polygon's outline is closed.
        (
            "polyline",
            r#"<polyline points="20,20 80,20 80,80 20,80" fill="yellow" stroke="red" stroke-width="8"/>"#,
            "50,50 #ffff00; 50,20 #ff0000; 80,50 #ff0000; 50,80 #ff0000; 22,50 #ffff00; 18,50 none",
        ),
        (
            "polygon",
            r#"<polygon points="20 20,80 20 80,80,20 80" fill="yellow" stroke="red" stroke-width="8"/>"#,
            "50,50 #ffff00; 50,20 #ff0000; 20,50 #ff0000; 18,50 #ff0000; 14,50 none",
        ),
    ]);
}

#[test]
fn path_commands() {
    // Section 8.3. Each path is a square or a triangle whose inside is known,
    // drawn with a different command.
    let square = "50,50 #ff0000; 23,23 #ff0000; 77,77 #ff0000; 17,50 none; 83,50 none; 50,17 none; 50,83 none";
    for (name, data) in [
        ("absolute lines", "M20,20 L80,20 L80,80 L20,80 Z"),
        ("relative lines", "m20,20 l60,0 l0,60 l-60,0 z"),
        ("horizontal and vertical", "M20 20H80V80H20Z"),
        ("relative horizontal and vertical", "m20 20h60v60h-60z"),
        // "If a moveto is followed by multiple pairs of coordinates, the
        // subsequent pairs are treated as implicit lineto commands."
        ("implicit lines", "M20 20 80 20 80 80 20 80z"),
        ("implicit relative lines", "m20 20 60 0 0 60-60 0z"),
        ("several arguments", "M20 20H40 60 80V50 80H20"),
        // 8.3.9: white space and commas only where numbers would run together.
        ("tight numbers", "M20,20L80,2e1,80,80.0,2.0E+1,80"),
        ("dots", "M20 20l60 .0.0 60-60-.0z"),
        ("signs", "M+20+20L+80+20+80+80+20+80z"),
        ("white space", "\n M\t20\r\n20 L 80 , 20 80 80 \n20 80 z \n"),
        // After "z" the next subpath starts where the last one did.
        (
            "relative move after close",
            "M20 20h30v30h-30zm30 0h30v30h-30zm0 30h30v30h-30zm-30 0h30v30h-30z",
        ),
        ("no move after close", "M20 20h60v30h-60zh60v60h-60z"),
        // A first "m" is absolute.
        ("relative first", "m20 20 60 0 0 60 -60 0"),
        // Curves whose control points lie on the line are that line.
        (
            "cubic lines",
            "M20 20C40 20 80 20 80 20S80 80 80 80 20 80 20 80z",
        ),
        (
            "relative cubic lines",
            "m20 20c20 0 60 0 60 0s0 60 0 60-60 0-60 0z",
        ),
        (
            "quadratic lines",
            "M20 20Q50 20 80 20Q80 50 80 80Q50 80 20 80z",
        ),
        (
            "relative quadratic lines",
            "m20 20q30 0 60 0q0 30 0 60q-30 0-60 0z",
        ),
        // Arcs with a zero radius are lines (F.6.2); with equal ends, nothing.
        (
            "arcs that are lines",
            "M20 20A0 9 0 0 0 80 20A9 0 0 1 1 80 80a5 5 0 0 0 0 0a0 0 0 0 0-60 0z",
        ),
    ] {
        draw(
            &format!("path {name}"),
            &format!(r#"<path d="{data}" fill="red"/>"#),
            square,
        );
    }
}

#[test]
fn curves() {
    draw_all(&[
        // A cubic from (10, 90) to (90, 90) with controls at height 10: at
        // t = 1/2 its height is 90 - 80 * 3/4 = 30.
        (
            "cubic",
            r#"<path d="M10 90C10 10 90 10 90 90" fill="red"/>"#,
            "50,33 #ff0000; 50,27 none; 25,50 #ff0000; 13,45 none; 87,45 none; 75,50 #ff0000",
        ),
        // The control of "S" mirrors the last one: up first, then down.
        (
            "smooth cubic",
            r#"<path d="M10 50C10 10 50 10 50 50S90 90 90 50z" fill="blue"/>"#,
            "30,23 #0000ff; 30,17 none; 30,53 none; 70,77 #0000ff; 70,83 none; 70,47 none",
        ),
        // Without a curve before it, the first control is the current point.
        (
            "smooth cubic first",
            r#"<path d="M10 90S90 10 90 90z" fill="blue"/>"#,
            "20,70 none; 70,58 #0000ff; 70,51 none",
        ),
        // A quadratic with its control at 10: height at the middle 50.
        (
            "quadratic",
            r#"<path d="M10 90Q50 10 90 90" fill="lime"/>"#,
            "50,53 #00ff00; 50,47 none; 30,65 #00ff00; 30,55 none",
        ),
        (
            "smooth quadratic",
            r#"<path d="M10 50Q30 10 50 50T90 50" fill="lime"/>"#,
            "30,33 #00ff00; 30,27 none; 70,67 #00ff00; 70,73 none; 70,47 none",
        ),
        (
            "relative smooth quadratic",
            r#"<path d="m10 50q20-40 40 0t40 0z" fill="lime"/>"#,
            "30,33 #00ff00; 30,27 none; 70,67 #00ff00; 70,73 none; 70,47 none",
        ),
        // "T" after another command: its control is the current point, a line.
        (
            "smooth quadratic first",
            r#"<path d="M10 90L10 10T90 90z" fill="lime"/>"#,
            "20,50 #00ff00; 45,55 #00ff00; 55,45 none",
        ),
    ]);
}

#[test]
fn arcs() {
    // Section 8.3.8: the four arcs through (50, 20) and (80, 50) with radius
    // 30 have their centre at (50, 50) or (80, 20).
    draw_all(&[
        (
            "arc small, sweep",
            r#"<path d="M50 20A30 30 0 0 1 80 50z" fill="red"/>"#,
            "68,32 #ff0000; 73,27 none; 60,40 none",
        ),
        (
            "arc small, no sweep",
            r#"<path d="M50 20A30 30 0 0 0 80 50z" fill="red"/>"#,
            "61,38 #ff0000; 55,45 none; 68,32 none",
        ),
        (
            "arc large, sweep",
            r#"<path d="M50 20A30 30 0 1 1 80 50z" fill="red"/>"#,
            "80,0.5 #ff0000; 99,30 #ff0000; 70,28 #ff0000; 60,40 none",
        ),
        (
            "arc large, no sweep",
            r#"<path d="M50 20A30 30 0 1 0 80 50z" fill="red"/>"#,
            "50,50 #ff0000; 23,50 #ff0000; 50,77 #ff0000; 70,30 none; 26,26 none",
        ),
        // "the flags ... no separators needed": 01 10 10 is 0, 1, 10, 10.
        (
            "arc flags run together",
            r#"<path d="M20 50a30 30 0 1160 0 30 30 0 01-60 0" fill="blue"/>"#,
            "50,50 #0000ff; 50,23 #0000ff; 50,77 #0000ff; 26,26 none; 72,72 none",
        ),
        // F.6.6: radii too small for the distance grow until they fit.
        (
            "arc radii too small",
            r#"<path d="M20 50A1 1 0 0 1 80 50A3 3 0 0 1 20 50" fill="blue"/>"#,
            "50,50 #0000ff; 50,23 #0000ff; 50,77 #0000ff; 26,26 none; 72,72 none",
        ),
        // Negative radii count without their sign.
        (
            "arc negative radii",
            r#"<path d="M20 50A-30 -30 0 0 1 80 50A30 30 0 0 1 20 50" fill="blue"/>"#,
            "50,50 #0000ff; 50,23 #0000ff; 50,77 #0000ff; 26,26 none",
        ),
        // An ellipse of 40 x 10 standing at 45 degrees.
        (
            "arc rotated",
            r#"<path d="M21.716 21.716A40 10 45 0 1 78.284 78.284A40 10 45 0 1 21.716 21.716" fill="blue"/>"#,
            "50,50 #0000ff; 73,73 #0000ff; 27,27 #0000ff; 50,30 none; 70,50 none; 55,45 #0000ff; 60,40 none",
        ),
    ]);
}

#[test]
fn errors_in_path_data() {
    // Section 8.3.2 and F.2: "The general rule for error handling in path data
    // is that the SVG user agent shall render a 'path' element up to (but not
    // including) the path command containing the first error".
    draw_all(&[
        (
            "path wrong letter",
            r#"<path d="M20 20H80V80 X 9 L0 100" fill="red"/>"#,
            "70,30 #ff0000; 77,70 #ff0000; 30,70 none; 10,90 none",
        ),
        (
            "path missing number",
            r#"<path d="M20 20H80V80L20" fill="red"/>"#,
            "70,30 #ff0000; 30,70 none",
        ),
        (
            "path without a move",
            r#"<path d="L80 20V80H20z" fill="red"/>"#,
            "50,50 none; 70,30 none",
        ),
        (
            "path bad arc flag",
            r#"<path d="M20 20H80V80A5 5 0 2 0 20 80" fill="red"/>"#,
            "70,30 #ff0000; 30,70 none",
        ),
    ]);
}

#[test]
fn fill_rules() {
    // Section 11.3: a square in a square, turned the same way and the other.
    let (same, other) = (
        "M10 10H90V90H10zM30 30H70V70H30z",
        "M10 10H90V90H10zM30 30V70H70V30z",
    );
    let shape = |data: &str, rule: &str| format!(r#"<path fill="red" d="{data}" {rule}/>"#);
    let full = "20,50 #ff0000; 50,50 #ff0000";
    let hole = "20,50 #ff0000; 50,50 none; 80,80 #ff0000";
    draw("fill rule default", &shape(same, ""), full);
    draw("nonzero same", &shape(same, r#"fill-rule="nonzero""#), full);
    draw(
        "nonzero other",
        &shape(other, r#"fill-rule="nonzero""#),
        hole,
    );
    draw("evenodd same", &shape(same, r#"fill-rule="evenodd""#), hole);
    draw(
        "evenodd other",
        &shape(other, r#"style="fill-rule: evenodd""#),
        hole,
    );
    // A star of five points: its middle is wound round twice.
    let star = "M50 5L76 86L7 36H93L24 86z";
    draw(
        "star nonzero",
        &shape(star, ""),
        "50,50 #ff0000; 50,15 #ff0000; 50,80 none",
    );
    draw(
        "star evenodd",
        &shape(star, r#"fill-rule="evenodd""#),
        "50,50 none; 50,15 #ff0000; 50,80 none",
    );
}

#[test]
fn strokes() {
    // Section 11.4.
    draw_all(&[
        // Drawn over the fill, half inside and half outside; width 1 by
        // default.
        (
            "stroke over fill",
            r#"<rect x="20" y="20" width="60" height="60" fill="yellow" stroke="blue" stroke-width="10"/>"#,
            "17,50 #0000ff; 23,50 #0000ff; 27,50 #ffff00; 13,50 none; 16.5,16.5 #0000ff",
        ),
        (
            "stroke width 0",
            r#"<rect x="20" y="20" width="60" height="60" fill="none" stroke="blue" stroke-width="0"/>"#,
            "20,50 none; 50,50 none",
        ),
        (
            "stroke default none",
            r#"<rect x="20" y="20" width="60" height="60" fill="none" stroke-width="20"/>"#,
            "20,50 none; 50,50 none",
        ),
        // Ends: from 30 to 70 with a width of 20.
        (
            "cap butt",
            r#"<path d="M30 50H70" stroke="red" stroke-width="20"/>"#,
            "33,42 #ff0000; 67,58 #ff0000; 27,50 none; 73,50 none",
        ),
        (
            "cap square",
            r#"<path d="M30 50H70" stroke="red" stroke-width="20" stroke-linecap="square"/>"#,
            "22,42 #ff0000; 78,58 #ff0000; 17,50 none; 83,50 none",
        ),
        (
            "cap round",
            r#"<path d="M30 50H70" stroke="red" stroke-width="20" stroke-linecap="round"/>"#,
            "23,50 #ff0000; 77,50 #ff0000; 22,42 none; 78,58 none; 17,50 none",
        ),
        // A closed shape has no ends.
        (
            "caps on a closed path",
            r#"<path d="M30 30H70V70H30z" fill="none" stroke="red" stroke-width="10" stroke-linecap="round" stroke-linejoin="bevel"/>"#,
            "30,35 #ff0000; 26,26 none; 74,74 none; 50,70 #ff0000",
        ),
        // Joins of a right angle at (50, 50), width 20: the mitre reaches the
        // corner (60, 40), the bevel cuts through (55, 45), round lies between.
        (
            "join miter",
            r#"<path d="M20 50H50V90" fill="none" stroke="red" stroke-width="20"/>"#,
            "58,42 #ff0000; 62,38 none; 42,58 #ff0000; 35,65 none",
        ),
        (
            "join bevel",
            r#"<path d="M20 50H50V90" fill="none" stroke="red" stroke-width="20" stroke-linejoin="bevel"/>"#,
            "57,43 none; 53,47 #ff0000; 42,58 #ff0000",
        ),
        (
            "join round",
            r#"<path d="M20 50H50V90" fill="none" stroke="red" stroke-width="20" stroke-linejoin="round"/>"#,
            "55.5,44.5 #ff0000; 58.5,41.5 none",
        ),
        // The limit is miter length / stroke width = 1 / sin(angle / 2): 1.414
        // for a right angle.
        (
            "miter limit cuts",
            r#"<path d="M20 50H50V90" fill="none" stroke="red" stroke-width="20" stroke-miterlimit="1.4"/>"#,
            "57,43 none; 53,47 #ff0000",
        ),
        (
            "miter limit just allows",
            r#"<path d="M20 50H50V90" fill="none" stroke="red" stroke-width="20" stroke-miterlimit="1.42"/>"#,
            "58,42 #ff0000",
        ),
        // With the default of 4, angles below 28.96 degrees are cut: here
        // atan(5 / 40) * 2 = 14.3.
        (
            "miter limit default",
            r#"<path d="M45 90L50 50L55 90" fill="none" stroke="red" stroke-width="6"/>"#,
            "50,40 none; 50,53 #ff0000",
        ),
        (
            "miter limit raised",
            r#"<path d="M45 90L50 50L55 90" fill="none" stroke="red" stroke-width="6" stroke-miterlimit="9"/>"#,
            "50,35 #ff0000; 50,24 none",
        ),
        // A subpath of no length: a dot for round and square ends, nothing for
        // butt ones (11.4, 'stroke-linecap').
        (
            "dots",
            r#"<g stroke="red" stroke-width="20"><path d="M20 20h0" stroke-linecap="round"/>
            <path d="M50 20h0" stroke-linecap="square"/><path d="M80 20h0"/><path d="M20 60z" stroke-linecap="round"/></g>"#,
            "20,20 #ff0000; 13,20 #ff0000; 12,12 none; 42,12 #ff0000; 58,28 #ff0000; 80,20 none; 20,60 #ff0000",
        ),
    ]);
}

#[test]
fn dashes() {
    draw_all(&[
        (
            "dashes",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="20,10"/>"#,
            "2,50 #ff0000; 17,50 #ff0000; 23,50 none; 27,50 none; 33,50 #ff0000; 47,50 #ff0000; 55,50 none; 63,50 #ff0000; 95,50 #ff0000",
        ),
        // "If an odd number of values is provided, then the list of values is
        // repeated": 20 on, 10 off, 5 on, 20 off, 10 on, 5 off.
        (
            "dashes odd",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="20 10 5"/>"#,
            "17,50 #ff0000; 25,50 none; 32.5,50 #ff0000; 38,50 none; 52,50 none; 58,50 #ff0000; 67.5,50 none; 73,50 #ff0000",
        ),
        (
            "dash offset",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="20,10" stroke-dashoffset="15"/>"#,
            "2,50 #ff0000; 8,50 none; 12,50 none; 18,50 #ff0000; 32,50 #ff0000; 38,50 none",
        ),
        (
            "dash offset negative",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="20,10" stroke-dashoffset="-5"/>"#,
            "2,50 none; 8,50 #ff0000; 22,50 #ff0000; 28,50 none; 38,50 #ff0000",
        ),
        // "If the sum of the values is zero, then the stroke is rendered as if
        // a value of none were specified."
        (
            "dashes of zero",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="0 0"/>"#,
            "2,50 #ff0000; 50,50 #ff0000; 97,50 #ff0000",
        ),
        // Round ends on dashes of no length are dots.
        (
            "dashes that are dots",
            r#"<path d="M10 50H90" stroke="red" stroke-width="10" stroke-dasharray="0 20" stroke-linecap="round"/>"#,
            "10,50 #ff0000; 13,50 #ff0000; 20,50 none; 30,50 #ff0000; 40,50 none; 50,50 #ff0000",
        ),
        // The pattern runs on around corners: 60 + 60 of 80 on, 20 off.
        (
            "dashes around a corner",
            r#"<path d="M20 20H80V80" fill="none" stroke="red" stroke-width="10" stroke-dasharray="80 20"/>"#,
            "50,20 #ff0000; 80,30 #ff0000; 80,37 #ff0000; 80,45 none; 80,57 none; 80,65 #ff0000",
        ),
        // Each subpath starts the pattern anew.
        (
            "dashes on two subpaths",
            r#"<path d="M0 30H50M0 70H50" stroke="red" stroke-width="10" stroke-dasharray="30 40"/>"#,
            "15,30 #ff0000; 40,30 none; 15,70 #ff0000; 40,70 none",
        ),
    ]);
}

#[test]
fn colors() {
    // Section 4.2 and 4.4, CSS2 colour units.
    let red = "50,50 #ff0000";
    for (value, probe) in [
        ("#f00", red),
        ("#FF0000", red),
        ("rgb(255,0,0)", red),
        ("rgb( 255 , 0 , 0 )", red),
        ("rgb(100%,0%,0%)", red),
        ("rgb(300,-10,0)", red),
        ("Red", red),
        ("#1a2b3c", "50,50 #1a2b3c"),
        ("rgb(20%, 40%, 60%)", "50,50 #336699"),
        ("none", "50,50 none"),
        // Not a colour: the property keeps its initial value, black.
        ("nonsense", "50,50 #000000"),
        ("#12", "50,50 #000000"),
        // SVG 2 section 13.2 asks for CSS Color 3 with these.
        ("rgba(255,0,0,0.5)", "50,50 #ff000080"),
        ("hsl(120,100%,25%)", "50,50 #008000"),
        ("hsla(240,100%,50%,0.25)", "50,50 #0000ff40"),
        ("transparent", "50,50 none"),
    ] {
        let name = format!("color {value}");
        draw(
            &name,
            &format!(r#"<rect width="100" height="100" fill="{value}"/>"#),
            probe,
        );
    }
    draw_all(&[
        // 'currentColor' is the 'color' of the element that uses it.
        (
            "currentColor",
            r#"<g color="blue"><rect width="40" height="100" fill="currentColor"/>
            <rect x="60" width="40" height="100" fill="currentColor" color="lime"/></g>"#,
            "20,50 #0000ff; 80,50 #00ff00",
        ),
        (
            "color inherited",
            r#"<g fill="blue"><g><rect width="40" height="100"/></g>
            <rect x="60" width="40" height="100" fill="inherit" stroke="inherit"/></g>"#,
            "20,50 #0000ff; 80,50 #0000ff",
        ),
    ]);
}

#[test]
fn every_color_name() {
    let names: Vec<(&str, &str)> = NAMES
        .split_whitespace()
        .map(|entry| entry.split_once(':').unwrap())
        .collect();
    assert_eq!(names.len(), 147);
    let (mut body, mut probes) = (String::new(), String::new());
    for (at, (name, color)) in names.iter().enumerate() {
        let (x, y) = (at % 13 * 7, at / 13 * 8);
        body += &format!(r#"<rect x="{x}" y="{y}" width="7" height="8" fill="{name}"/>"#);
        probes += &format!("{}.5,{} #{color};", x + 3, y + 4);
    }
    draw("color names", &body, &probes);
}

#[test]
fn opacity() {
    // Sections 11.3, 11.4 and 14.5. Half opaque red on blue is 128, 0, 127.
    draw_all(&[
        (
            "fill opacity",
            r#"<rect width="100" height="50" fill="blue"/><rect y="25" width="100" height="50" fill="red" fill-opacity="0.5"/>"#,
            "50,12 #0000ff; 50,37 #80007f; 50,62 #ff000080; 50,87 none",
        ),
        // The stroke lies over the fill, so both show in the inner half.
        (
            "stroke opacity",
            r#"<rect x="30" y="30" width="40" height="40" fill="blue" stroke="red" stroke-opacity="0.5" stroke-width="20"/>"#,
            "50,50 #0000ff; 35,50 #80007f; 25,50 #ff000080",
        ),
        // 'opacity' takes the whole element at once.
        (
            "opacity of one element",
            r#"<rect x="30" y="30" width="40" height="40" fill="blue" stroke="red" opacity="0.5" stroke-width="20"/>"#,
            "50,50 #0000ff80; 35,50 #ff000080; 25,50 #ff000080",
        ),
        (
            "opacity of a group",
            r#"<g opacity="0.5"><rect width="60" height="100" fill="blue"/><rect x="40" width="60" height="100" fill="red"/></g>"#,
            "20,50 #0000ff80; 50,50 #ff000080; 80,50 #ff000080",
        ),
        // Nested groups multiply; values are cut to 0 and 1.
        (
            "opacity nested",
            r#"<g opacity="0.5"><g opacity="0.5"><rect width="50" height="50" fill="red"/></g></g>
            <rect x="50" width="50" height="50" fill="red" opacity="7"/><rect y="50" width="50" height="50" fill="red" opacity="-1"/>"#,
            "25,25 #ff000040; 75,25 #ff0000; 25,75 none",
        ),
        (
            "opacity not inherited",
            r#"<g fill-opacity="0.5"><rect width="50" height="100" fill="red"/><rect x="50" width="50" height="100" fill="red" fill-opacity="1"/></g>"#,
            "25,50 #ff000080; 75,50 #ff0000",
        ),
        // Drawn in order: what comes later lies on top (3.3).
        (
            "painter's order",
            r#"<rect width="60" height="60" fill="red"/><rect x="40" y="40" width="60" height="60" fill="lime"/>"#,
            "20,20 #ff0000; 50,50 #00ff00; 80,80 #00ff00",
        ),
    ]);
}

#[test]
fn display_and_visibility() {
    // Section 11.5: 'display' takes away a whole subtree, 'visibility' is
    // inherited and a child may be visible again.
    draw_all(&[
        (
            "display none",
            r#"<g display="none"><rect width="100" height="50" fill="red" display="inline"/></g><rect y="50" width="100" height="50" fill="red"/>"#,
            "50,25 none; 50,75 #ff0000",
        ),
        (
            "visibility",
            r#"<g visibility="hidden"><rect width="100" height="50" fill="red"/><rect y="50" width="100" height="25" fill="red" visibility="visible"/></g>
            <rect y="75" width="100" height="25" fill="red" visibility="collapse"/>"#,
            "50,25 none; 50,62 #ff0000; 50,87 none",
        ),
        // Elements that are never drawn by themselves (5.3).
        (
            "defs",
            r#"<defs><rect width="100" height="100" fill="red"/></defs><title>t</title><desc>d</desc>
            <metadata><rect width="100" height="100" fill="red"/></metadata><symbol><rect width="100" height="100" fill="red"/></symbol>
            <clipPath id="c"><rect width="100" height="100" fill="red"/></clipPath><rect y="90" width="100" height="10" fill="blue"/>"#,
            "50,50 none; 50,95 #0000ff",
        ),
        // Unknown elements and elements of other languages show nothing.
        (
            "unknown elements",
            r#"<nonsense><rect width="100" height="100" fill="red"/></nonsense>
            <x:rect xmlns:x="http://example.org/" width="100" height="100" fill="red"/><rect y="90" width="100" height="10" fill="blue"/>"#,
            "50,50 none; 50,95 #0000ff",
        ),
        // 'a' is a plain container (17.1).
        (
            "link",
            r##"<a xlink:href="#x"><rect width="100" height="100" fill="red"/></a>"##,
            "50,50 #ff0000",
        ),
    ]);
}

#[test]
fn switches() {
    // Section 5.8: the first direct child whose tests are all true.
    draw_all(&[
        (
            "switch",
            r#"<switch><rect width="100" height="100" fill="red" requiredExtensions="http://example.org/none"/>
            <rect width="50" height="100" fill="lime"/><rect width="100" height="100" fill="blue"/></switch>"#,
            "25,50 #00ff00; 75,50 none",
        ),
        // An empty 'systemLanguage' and an unknown extension are false, on
        // any element.
        (
            "conditions outside a switch",
            r#"<rect width="100" height="50" fill="red" systemLanguage=""/><rect width="100" height="50" fill="red" requiredExtensions="http://example.org/none"/>
            <rect y="50" width="100" height="50" fill="blue" requiredFeatures="http://www.w3.org/TR/SVG11/feature#Shape"/>"#,
            "50,25 none; 50,75 #0000ff",
        ),
    ]);
}

#[test]
fn transforms() {
    // Section 7.6. A bar of 40 x 10 from the origin, moved about.
    let bar = |transform: &str| {
        format!(r#"<rect width="40" height="10" fill="red" transform="{transform}"/>"#)
    };
    for (transform, probes) in [
        (
            "translate(20,30)",
            "22,32 #ff0000; 57,37 #ff0000; 17,35 none; 63,35 none",
        ),
        ("translate(20)", "22,5 #ff0000; 57,5 #ff0000; 40,13 none"),
        ("translate(20 30)", "22,32 #ff0000; 57,37 #ff0000"),
        ("scale(2)", "77,17 #ff0000; 83,10 none; 40,23 none"),
        ("scale(1,5)", "37,47 #ff0000; 43,20 none; 20,53 none"),
        (
            "scale(-1,1) translate(-50)",
            "47,5 #ff0000; 13,5 #ff0000; 7,5 none",
        ),
        // Positive angles turn clockwise on screen: x towards y.
        (
            "translate(50,50) rotate(90)",
            "45,70 #ff0000; 42,87 #ff0000; 55,70 none; 45,45 none",
        ),
        ("translate(50,50) rotate(-90)", "55,30 #ff0000; 45,30 none"),
        ("rotate(180,20,5)", "2,2 #ff0000; 37,7 #ff0000"),
        (
            "rotate(90 20 20)",
            "35,5 #ff0000; 32,37 #ff0000; 27,20 none",
        ),
        // skewX moves x by y tan(a), skewY moves y by x tan(a).
        ("skewX(45)", "5,2 #ff0000; 44,8 #ff0000; 2,8 none"),
        (
            "skewY(45)",
            "20,25 #ff0000; 37,42 #ff0000; 20,15 none; 20,35 none",
        ),
        // a b c d e f: x' = a x + c y + e, y' = b x + d y + f.
        ("matrix(1 0 0 1 20 30)", "22,32 #ff0000; 57,37 #ff0000"),
        (
            "matrix(0,1,-1,0,50,50)",
            "45,70 #ff0000; 42,87 #ff0000; 55,70 none",
        ),
        ("matrix(2 0 0 3 0 0)", "77,27 #ff0000; 40,33 none"),
        // A list applies as if nested: the last one nearest to the shape.
        (
            "translate(20,30) scale(2)",
            "22,32 #ff0000; 97,47 #ff0000; 50,53 none",
        ),
        (
            "scale(2),translate(20,30)",
            "42,62 #ff0000; 97,77 #ff0000; 38,70 none",
        ),
        (
            "  translate( 20 , 30 )\n scale ( .5 , .5 ) ",
            "22,32 #ff0000; 37,33 #ff0000; 43,32 none",
        ),
        ("translate(2e1,+3.0E1)", "22,32 #ff0000; 57,37 #ff0000"),
        ("", "2,2 #ff0000; 37,7 #ff0000"),
        // A scale of zero leaves nothing to draw.
        ("scale(0)", "2,2 none; 20,5 none"),
    ] {
        draw(&format!("transform {transform}"), &bar(transform), probes);
    }
    draw_all(&[
        (
            "transform nested",
            r#"<g transform="translate(50,50)"><g transform="rotate(90)"><rect width="40" height="10" fill="red"/></g></g>"#,
            "45,70 #ff0000; 55,70 none",
        ),
        // The stroke is transformed with the shape: 10 across becomes 40.
        (
            "transform of a stroke",
            r#"<path d="M0 10V20" stroke="red" stroke-width="10" transform="translate(50) scale(4,1)"/>"#,
            "33,15 #ff0000; 67,15 #ff0000; 27,15 none; 50,7 none",
        ),
    ]);
}

#[test]
fn view_boxes() {
    // Sections 7.7 and 7.8. A 20 x 20 box holds one red square filling it,
    // with blue beyond it that must be cut off or show, by the alignment.
    let file = |size: (u32, u32), attributes: &str| {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" {attributes}>\
             <rect x=\"-100\" y=\"-100\" width=\"300\" height=\"300\" fill=\"blue\"/>\
             <rect width=\"20\" height=\"20\" fill=\"red\"/>\
             <rect width=\"10\" height=\"10\" fill=\"lime\"/></svg>",
            size.0, size.1
        )
    };
    let check = |name: &str, size, attributes: &str, probes: &str| {
        whole(
            &format!("viewBox {name}"),
            &file(size, attributes),
            size,
            probes,
        );
    };
    check(
        "scaled",
        (100, 100),
        r#"viewBox="0 0 20 20""#,
        "25,25 #00ff00; 75,25 #ff0000; 97,97 #ff0000",
    );
    check(
        "commas",
        (100, 100),
        r#"viewBox="0,0,20,20""#,
        "25,25 #00ff00; 75,25 #ff0000",
    );
    check(
        "moved",
        (100, 100),
        r#"viewBox="-10 -10 20 20""#,
        "25,25 #0000ff; 75,75 #00ff00",
    );
    // 200 x 100: the box takes 100 x 100, at the left, middle, or right.
    let wide = (200, 100);
    for (align, probes) in [
        ("xMinYMid", "25,25 #00ff00; 75,75 #ff0000; 110,50 #0000ff"),
        (
            "xMidYMid",
            "40,50 #0000ff; 75,25 #00ff00; 125,75 #ff0000; 160,50 #0000ff",
        ),
        ("xMaxYMid", "90,50 #0000ff; 125,25 #00ff00; 175,75 #ff0000"),
        (
            "xMidYMin meet",
            "40,50 #0000ff; 75,25 #00ff00; 125,75 #ff0000",
        ),
        // slice: scaled by 10 to 200 x 200, seen from the top, middle, bottom.
        (
            "xMidYMin slice",
            "50,50 #00ff00; 150,50 #ff0000; 50,95 #00ff00",
        ),
        (
            "xMidYMid slice",
            "50,25 #00ff00; 50,75 #ff0000; 150,25 #ff0000",
        ),
        ("xMidYMax slice", "50,5 #ff0000; 50,95 #ff0000"),
        // none: 10 across, 5 down.
        (
            "none",
            "50,25 #00ff00; 150,25 #ff0000; 95,45 #00ff00; 95,55 #ff0000",
        ),
    ] {
        let attributes = format!(r#"viewBox="0 0 20 20" preserveAspectRatio="{align}""#);
        check(align, wide, &attributes, probes);
    }
    check(
        "default alignment",
        wide,
        r#"viewBox="0 0 20 20""#,
        "40,50 #0000ff; 75,25 #00ff00; 160,50 #0000ff",
    );
    let tall = (100, 200);
    for (align, probes) in [
        ("xMidYMin", "25,25 #00ff00; 50,110 #0000ff"),
        (
            "xMidYMid",
            "50,40 #0000ff; 25,75 #00ff00; 75,125 #ff0000; 50,160 #0000ff",
        ),
        ("xMidYMax", "50,90 #0000ff; 25,125 #00ff00; 75,175 #ff0000"),
        (
            "xMinYMid slice",
            "50,50 #00ff00; 50,150 #ff0000; 95,50 #00ff00",
        ),
        ("xMidYMid slice", "25,50 #00ff00; 75,50 #ff0000"),
        ("xMaxYMid slice", "5,50 #ff0000; 95,50 #ff0000"),
    ] {
        let attributes = format!(r#"viewBox="0 0 20 20" preserveAspectRatio="{align}""#);
        check(&format!("tall {align}"), tall, &attributes, probes);
    }
}

#[test]
fn size_of_the_drawing() {
    // Section 7.2 and 7.12. Without a width and height the view box gives the
    // proportions; with one of them, the other follows (CSS 2.1 10.3.2).
    let red = r#"<rect width="1000" height="1000" fill="red"/>"#;
    let file = |attributes: &str| {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}>{red}</svg>"#)
    };
    let all = "1,1 #ff0000; 39,19 #ff0000";
    for (attributes, size) in [
        (r#"width="40" height="20""#, (40, 20)),
        (r#"width="40px" height="20px""#, (40, 20)),
        (r#"viewBox="0 0 40 20""#, (40, 20)),
        (
            r#"width="100%" height="100%" viewBox="0 0 40 20""#,
            (40, 20),
        ),
        // 7.10 and CSS 2.1: 96 px, 72 pt, 6 pc, 2.54 cm, 25.4 mm are one inch.
        (r#"width="1in" height="36pt""#, (96, 48)),
        (r#"width="3pc" height="12pt""#, (48, 16)),
        (r#"width="5.08cm" height="25.4mm""#, (192, 96)),
        (r#"width="5.5e1" height="+20""#, (55, 20)),
    ] {
        let probes = if size.0 >= 40 { all } else { "1,1 #ff0000" };
        whole(
            &format!("size {attributes}"),
            &file(attributes),
            size,
            probes,
        );
    }
}

#[test]
fn units() {
    // Section 7.10. Percentages are of the width, the height, or
    // sqrt((w^2 + h^2) / 2) of the viewport; em is the font size.
    draw_all(&[
        (
            "units absolute",
            r#"<rect width="1cm" height="10mm" fill="red"/><rect x="50" width="0.5in" height="18pt" fill="blue"/><rect y="60" width="2pc" height="16px" fill="lime"/>"#,
            "36,36 #ff0000; 39.5,20 none; 96,22 #0000ff; 75,26 none; 30,74 #00ff00; 34,70 none",
        ),
        (
            "units percent",
            r#"<rect x="50%" y="10%" width="40%" height="20%" fill="red"/><circle cx="50%" cy="70%" r="20%" fill="blue"/>"#,
            "52,12 #ff0000; 88,28 #ff0000; 48,20 none; 50,53 #0000ff; 50,87 #0000ff; 50,47 none",
        ),
        (
            "units em",
            r#"<g font-size="20"><rect width="2em" height="1em" fill="red"/></g><rect y="50" width="4em" height="1em" font-size="10px" fill="blue"/>"#,
            "37,17 #ff0000; 43,10 none; 20,23 none; 37,57 #0000ff; 43,55 none",
        ),
        (
            "units of a stroke",
            r#"<path d="M50 0V100" stroke="red" stroke-width="20%"/>"#,
            "42,50 #ff0000; 58,50 #ff0000; 37,50 none; 63,50 none",
        ),
    ]);
    // In a viewport of 200 x 100, 10% of the diagonal measure is 15.81.
    whole(
        "units percent of other",
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><circle cx="50%" cy="50%" r="10%"/></svg>"#,
        (200, 100),
        "100,50 #000000; 86,50 #000000; 82,50 none; 114,50 #000000; 118,50 none; 100,36 #000000",
    );
}

#[test]
fn nested_viewports() {
    // Section 7.9 and 14.3.3: an inner 'svg' has its own units and cuts off
    // what leaves it, unless 'overflow' says otherwise.
    draw_all(&[
        (
            "inner svg",
            r#"<svg x="20" y="30" width="40" height="40" viewBox="0 0 10 10"><rect x="-5" y="-5" width="10" height="10" fill="red"/></svg>"#,
            "22,32 #ff0000; 37,47 #ff0000; 43,50 none; 17,40 none; 30,27 none",
        ),
        (
            "inner svg visible",
            r#"<svg x="20" y="30" width="40" height="40" viewBox="0 0 10 10" overflow="visible"><rect x="-5" y="-5" width="10" height="10" fill="red"/></svg>"#,
            "22,32 #ff0000; 37,47 #ff0000; 43,50 none; 2,12 #ff0000",
        ),
        (
            "inner svg percent",
            r#"<svg x="20" y="20" width="60" height="60"><rect width="50%" height="50%" fill="red"/></svg>"#,
            "22,22 #ff0000; 47,47 #ff0000; 53,30 none",
        ),
        (
            "inner svg defaults",
            r#"<svg><rect width="50%" height="100%" fill="red"/></svg><svg width="0" height="50"><rect width="100" height="100" fill="blue"/></svg>"#,
            "47,97 #ff0000; 53,50 none",
        ),
    ]);
}

#[test]
fn reuse() {
    // Sections 5.5 and 5.6.
    draw_all(&[
        (
            "use",
            r##"<defs><rect id="r" width="20" height="20"/></defs><use xlink:href="#r" x="10" y="10" fill="red"/>
            <use xlink:href="#r" transform="translate(50,50) scale(2)" fill="blue"/>"##,
            "12,12 #ff0000; 27,27 #ff0000; 33,20 none; 52,52 #0000ff; 87,87 #0000ff; 93,80 none",
        ),
        // SVG 2 section 16.1.1: 'href' without a prefix, which wins.
        (
            "use plain href",
            r##"<rect id="a" width="20" height="20" fill="red"/><rect id="b" width="20" height="20" fill="blue"/><use href="#a" xlink:href="#b" x="50" y="50"/>"##,
            "60,60 #ff0000; 10,10 #0000ff",
        ),
        // References may point forward, and to elements that are drawn anyway.
        (
            "use forward",
            r##"<use xlink:href="#later" x="50"/><g id="later"><rect width="30" height="30" fill="lime"/></g>"##,
            "10,10 #00ff00; 60,10 #00ff00; 40,10 none",
        ),
        // The used element keeps its own properties and inherits the rest from
        // 'use', not from where it stands.
        (
            "use inherits",
            r##"<g fill="red" stroke-width="10"><rect id="s" x="10" y="10" width="20" height="20"/></g><use xlink:href="#s" x="50" fill="blue"/>"##,
            "20,20 #ff0000; 70,20 #0000ff",
        ),
        (
            "use of a use",
            r##"<defs><rect id="u1" width="10" height="10" fill="red"/><use id="u2" xlink:href="#u1" x="20"/></defs><use xlink:href="#u2" y="40"/>"##,
            "25,45 #ff0000; 5,45 none; 25,5 none",
        ),
        // A symbol is a viewport of the size 'use' gives, 100% by default.
        (
            "symbol",
            r##"<symbol id="y" viewBox="0 0 10 10"><rect width="5" height="5" fill="red"/><rect x="5" y="5" width="50" height="50" fill="blue"/></symbol>
            <use xlink:href="#y" x="10" y="10" width="40" height="40"/>"##,
            "12,12 #ff0000; 27,27 #ff0000; 32,32 #0000ff; 47,47 #0000ff; 53,53 none; 40,20 none",
        ),
        (
            "symbol whole size",
            r##"<symbol id="y" viewBox="0 0 10 10"><rect width="5" height="5" fill="red"/></symbol><use xlink:href="#y"/>"##,
            "2,2 #ff0000; 47,47 #ff0000; 53,20 none",
        ),
        (
            "use of an inner svg",
            r##"<defs><svg id="v" width="10" height="10" viewBox="0 0 1 1"><rect width="1" height="1" fill="red"/></svg></defs><use xlink:href="#v" x="20" y="20" width="50" height="50"/>"##,
            "22,22 #ff0000; 67,67 #ff0000; 73,50 none",
        ),
        // F.2 and 5.6: missing targets, other files, and loops draw nothing,
        // and the rest of the drawing stands.
        (
            "use of nothing",
            r##"<use xlink:href="#none"/><use xlink:href="other.svg#a"/><use/><use xlink:href=""/><rect y="50" width="100" height="50" fill="red"/>"##,
            "50,25 none; 50,75 #ff0000",
        ),
    ]);
}

#[test]
fn style_sheets() {
    // Chapter 6 and CSS 2.1 selectors.
    let rect = r#"<rect id="i" class="c other" width="100" height="100" fill="red"/>"#;
    let green = "50,50 #008000";
    for (name, style) in [
        ("element", "rect{fill:green}"),
        ("class", ".c{fill:green}"),
        ("id", "#i{fill:green}"),
        ("universal", "*{fill:green}"),
        ("element and class", "rect.other{fill:green}"),
        ("two classes", ".c.other { fill : green ; }"),
        ("group", "circle, .none, rect {fill:green}"),
        ("descendant", "svg rect{fill:green}"),
        ("child", "svg > rect{fill:green}"),
        ("first child", "rect:first-child{fill:red} .c{fill:green}"),
        ("attribute", "rect[id]{fill:green}"),
        ("attribute value", "rect[id=\"i\"]{fill:green}"),
        (
            "comments",
            "/* rect{fill:blue} */ rect{/*x*/fill:/*y*/green}",
        ),
        ("later wins", "rect{fill:blue} rect{fill:green}"),
        (
            "specific wins",
            "#i{fill:green} rect.c.other{fill:blue} .c{fill:blue} rect{fill:blue}",
        ),
        ("important", "rect{fill:green !important} #i{fill:blue}"),
        (
            "broken declaration",
            "rect{fill:green;fill:;stroke;nonsense:1;:x}",
        ),
        ("broken rule", "rect..{fill:blue} rect{fill:green}"),
        (
            "at rules",
            "@charset \"utf-8\"; @import url(x.css); rect{fill:green} @font-face{font-family:x} @page{margin:1cm}",
        ),
        (
            "no match",
            "rect{fill:green} rect.no{fill:blue} g rect{fill:blue} circle{fill:blue}",
        ),
    ] {
        let body = format!(r#"<style type="text/css">{style}</style>{rect}"#).replace('>', "&gt;");
        // Only the ">" of the selector is escaped, not the tags'.
        let body = body
            .replace("css\"&gt;", "css\">")
            .replace("</style&gt;", "</style>")
            .replace("/&gt;", "/>");
        draw(&format!("style {name}"), &body, green);
    }
    draw_all(&[
        (
            "style in CDATA",
            r#"<style><![CDATA[ svg > rect { fill: green } ]]></style><rect width="100" height="100"/>"#,
            green,
        ),
        // 6.4: presentation attributes are weaker than any rule, and the
        // 'style' attribute stronger.
        (
            "style attribute wins",
            r#"<style>#k{fill:blue}</style><rect id="k" width="100" height="100" fill="red" style="fill:green"/>"#,
            green,
        ),
        (
            "important beats the attribute",
            r#"<style>rect{fill:green!important}</style><rect width="100" height="100" style="fill:red"/>"#,
            green,
        ),
        (
            "style attribute",
            r#"<rect width="100" height="100" style=" fill : green ; stroke:none; opacity:.5"/>"#,
            "50,50 #00800080",
        ),
        // Inherited values are weaker than anything on the element itself.
        (
            "inherited is weakest",
            r#"<style>*{fill:green}</style><g style="fill:red !important"><rect width="100" height="100"/></g>"#,
            green,
        ),
        // The sheet applies to elements before it too.
        (
            "style at the end",
            r#"<rect width="100" height="100"/><style>rect{fill:green}</style>"#,
            green,
        ),
        (
            "other style language",
            r#"<style type="text/x-other">rect{fill:red}</style><rect width="100" height="100" fill="green"/>"#,
            green,
        ),
        // Lengths in CSS properties with units; "stroke-width" from a rule.
        (
            "style lengths",
            r#"<style>path{stroke:green;stroke-width:20px}</style><path d="M50 0V100"/>"#,
            "42,50 #008000; 58,50 #008000; 37,50 none",
        ),
    ]);
}

#[test]
fn linear_gradients() {
    // Section 13.2. Probes at a quarter and three quarters between #000000 and
    // #ff0000 (64 and 191), 2 units wide at most: +-3.
    let cases = [
        // Along the box of the shape by default: from 20 to 80.
        (
            "gradient default",
            r#"<linearGradient id="g"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect x="20" width="60" height="100" fill="url(#g)"/>"#,
            "35,50 #400000; 50,50 #800000; 65,10 #bf0000; 65,90 #bf0000; 17,50 none",
        ),
        (
            "gradient down",
            r#"<linearGradient id="g" x1="0" y1="0" x2="0" y2="100%"><stop offset="0%" stop-color="black"/><stop offset="100%" stop-color="red"/></linearGradient>
            <rect y="20" width="100" height="60" fill="url(#g)"/>"#,
            "50,35 #400000; 10,50 #800000; 90,65 #bf0000",
        ),
        (
            "gradient in user space",
            r#"<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" x2="100"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect x="20" width="60" height="100" fill="url(#g)"/>"#,
            "25,50 #400000; 50,50 #800000; 75,50 #bf0000",
        ),
        // Before the first and after the last stop: their colours.
        (
            "gradient stops",
            r#"<linearGradient id="g"><stop offset="0.2" stop-color="lime"/><stop offset=".5" stop-color="blue"/><stop offset=".5" stop-color="red"/><stop offset="0.8" stop-color="black"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)"/>"#,
            "10,50 #00ff00; 34.5,50 #00847b; 47.5,50 #0015ea; 52.5,50 #ea0000; 64.5,50 #840000; 90,50 #000000",
        ),
        // "each gradient offset is constrained to be greater than or equal to"
        // the ones before: the second stop counts as 0.6.
        (
            "gradient stops out of order",
            r#"<linearGradient id="g"><stop offset="0.6" stop-color="lime"/><stop offset="0.2" stop-color="red"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)"/>"#,
            "20,50 #00ff00; 55,50 #00ff00; 65,50 #ff0000; 90,50 #ff0000",
        ),
        (
            "gradient reflected",
            r#"<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" x2="20" spreadMethod="reflect"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)"/>"#,
            "9.5,50 #790000; 14.5,50 #b90000; 25.5,50 #b90000; 35.5,50 #390000; 44.5,50 #390000; 95.5,50 #c60000",
        ),
        (
            "gradient repeated",
            r#"<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="40" x2="60" spreadMethod="repeat"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)"/>"#,
            "5.5,50 #460000; 15.5,50 #c60000; 25.5,50 #460000; 54.5,50 #b90000; 64.5,50 #390000; 95.5,50 #c60000",
        ),
        // The angle: x + y runs from 0 to 200.
        (
            "gradient diagonal",
            r#"<linearGradient id="g" x2="1" y2="1"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)"/>"#,
            "25,25 #400000; 10,40 #400000; 50,50 #800000; 90,10 #800000; 75,75 #bf0000",
        ),
        (
            "gradient transform",
            r#"<linearGradient id="g" gradientUnits="userSpaceOnUse" x2="100" gradientTransform="rotate(90)"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)"/>"#,
            "20,25 #400000; 80,25 #400000; 50,75 #bf0000",
        ),
        // Stops, and attributes not given, come through 'xlink:href'.
        (
            "gradient by reference",
            r##"<linearGradient id="a"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <linearGradient id="b" xlink:href="#a" gradientUnits="userSpaceOnUse" x2="50"/><linearGradient id="g" xlink:href="#b" y2="0"/>
            <rect width="100" height="100" fill="url(#g)"/>"##,
            "25,50 #800000; 37.5,50 #bf0000; 75,50 #ff0000",
        ),
        // Alpha is interpolated apart from colour, not premultiplied.
        (
            "gradient opacity",
            r#"<linearGradient id="g"><stop offset="0" stop-color="red" stop-opacity="0"/><stop offset="1" stop-color="red"/></linearGradient>
            <rect width="100" height="50" fill="url(#g)"/><rect y="50" width="100" height="50" fill="url(#g)" fill-opacity="0.5"/>"#,
            "50,25 #ff000080; 75,25 #ff0000bf; 50,75 #ff000040; 98,75 #ff00007d",
        ),
        (
            "gradient on a stroke",
            r#"<linearGradient id="g" gradientUnits="userSpaceOnUse" x2="100"><stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/></linearGradient>
            <path d="M0 50H100" stroke="url(#g)" stroke-width="20"/>"#,
            "25,50 #400000; 75,45 #bf0000; 50,37 none",
        ),
        (
            "gradient currentColor",
            r#"<linearGradient id="g" color="blue"><stop offset="0" stop-color="currentColor"/><stop offset="1" style="stop-color:currentColor;color:lime"/></linearGradient>
            <rect width="100" height="100" fill="url(#g)" color="red"/>"#,
            "2,50 #0005fa; 98,50 #00fa05",
        ),
    ];
    for (name, body, probes) in cases {
        whole_within(name, &wrapped(body), (100, 100), probes, 4);
    }
}

#[test]
fn gradients_of_few_stops() {
    // 13.2.4 and 13.2.2.
    let gradient = |stops: &str, more: &str| {
        format!(
            r#"<linearGradient id="g" {more}>{stops}</linearGradient><rect width="100" height="100" fill="url(#g)"/>"#
        )
    };
    let two = r#"<stop offset="0" stop-color="red"/><stop offset="1" stop-color="lime"/>"#;
    // "If no stops are defined, then painting shall occur as if 'none'".
    draw("gradient no stops", &gradient("", ""), "50,50 none");
    // "If one stop is defined, then paint with the solid color fill".
    draw(
        "gradient one stop",
        &gradient(r#"<stop offset="0.5" stop-color="red"/>"#, ""),
        "5,50 #ff0000; 95,50 #ff0000",
    );
    // "If x1 = x2 and y1 = y2, then the area to be painted will be painted as
    // a single color using the color and opacity of the last gradient stop."
    draw(
        "gradient no length",
        &gradient(two, r#"x1="0.5" x2="0.5""#),
        "5,50 #00ff00; 95,50 #00ff00",
    );
    // 7.11: a box without height gives no units to work in, so the paint is
    // not used; with a fallback, that colour is.
    draw(
        "gradient on a flat box",
        &format!(
            r#"<linearGradient id="g">{two}</linearGradient><path d="M0 30H100" stroke="url(#g)" stroke-width="20"/><path d="M0 70H100" stroke="url(#g) blue" stroke-width="20"/>"#
        ),
        "50,30 none; 50,70 #0000ff",
    );
    // 11.2: "url(#missing) color" is the colour; without one the drawing is in
    // error, and SVG 2 (13.2) takes 'none'.
    draw(
        "paint fallback",
        r#"<rect width="100" height="50" fill="url(#missing) red"/><rect y="50" width="100" height="50" fill="url(#missing)"/>"#,
        "50,25 #ff0000; 50,75 none",
    );
    draw(
        "paint fallback none",
        r##"<rect width="100" height="50" fill="url(#missing) none"/><rect id="r" y="50" width="100" height="50" fill="url(#r) #00f"/>"##,
        "50,25 none; 50,75 #0000ff",
    );
}

#[test]
fn radial_gradients() {
    // Section 13.2.3.
    let stops = r#"<stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/>"#;
    let cases = [
        // By default the centre and half the box.
        (
            "radial default",
            "",
            "50,50 #000000; 75,50 #800000; 50,12.5 #bf0000; 5,5 #ff0000",
        ),
        (
            "radial in user space",
            r#"gradientUnits="userSpaceOnUse" cx="20" cy="20" r="80""#,
            "20,20 #000000; 60,20 #800000; 20,60 #800000; 95,95 #ff0000",
        ),
        (
            "radial repeated",
            r#"gradientUnits="userSpaceOnUse" cx="50" cy="50" r="20" spreadMethod="repeat""#,
            "59.5,50.5 #790000; 64.5,50.5 #b90000; 75.5,50.5 #460000; 50.5,84.5 #b90000",
        ),
        (
            "radial reflected",
            r#"gradientUnits="userSpaceOnUse" cx="50" cy="50" r="20" spreadMethod="reflect""#,
            "64.5,50.5 #b90000; 75.5,50.5 #b90000; 84.5,50.5 #460000",
        ),
        // The focus at the left edge of half the radius: from (25, 50), the
        // circle of radius 50 is 75 away to the right and 25 to the left.
        (
            "radial focus",
            r#"gradientUnits="userSpaceOnUse" cx="50" cy="50" r="50" fx="25""#,
            "25,50 #000000; 62.5,50 #800000; 12.5,50 #800000; 81.25,50 #bf0000",
        ),
        // An ellipse through a transform: twice as wide as high.
        (
            "radial transformed",
            r#"gradientUnits="userSpaceOnUse" cx="0" cy="0" r="25" gradientTransform="translate(50 50) scale(2 1)""#,
            "75,50 #800000; 50,62.5 #800000; 50,80 #ff0000",
        ),
    ];
    for (name, attributes, probes) in cases {
        let body = format!(
            r#"<radialGradient id="g" {attributes}>{stops}</radialGradient><rect width="100" height="100" fill="url(#g)"/>"#
        );
        whole_within(name, &wrapped(&body), (100, 100), probes, 5);
    }
    // A radius of zero: the colour of the last stop.
    draw(
        "radial no radius",
        &format!(
            r#"<radialGradient id="g" r="0">{stops}</radialGradient><rect width="100" height="100" fill="url(#g)"/>"#
        ),
        "50,50 #ff0000; 5,5 #ff0000",
    );
    // In a box that is not square the circles are ellipses.
    whole_within(
        "radial in a flat box",
        &wrapped(&format!(
            r#"<radialGradient id="g">{stops}</radialGradient><rect y="25" width="100" height="50" fill="url(#g)"/>"#
        )),
        (100, 100),
        "75,50 #800000; 50,62.5 #800000; 5,30 #ff0000",
        5,
    );
}

#[test]
fn patterns() {
    // Section 13.3: tiles of 20 with a red square of 10 in the corner.
    let square = r#"<rect width="10" height="10" fill="red"/>"#;
    let tiles = "5,5 #ff0000; 15,5 none; 5,15 none; 25,25 #ff0000; 85,45 #ff0000; 95,45 none";
    for (name, attributes, content, probes) in [
        (
            "pattern in user space",
            r#"width="20" height="20" patternUnits="userSpaceOnUse""#,
            square,
            tiles,
        ),
        // In units of the box: a fifth of 100, with contents in user space.
        (
            "pattern in the box",
            r#"width="0.2" height="20%""#,
            square,
            tiles,
        ),
        (
            "pattern contents in the box",
            r#"width="0.2" height="0.2" patternContentUnits="objectBoundingBox""#,
            r#"<rect width="0.1" height="0.1" fill="red"/>"#,
            tiles,
        ),
        (
            "pattern with a view box",
            r#"width="20" height="20" patternUnits="userSpaceOnUse" viewBox="0 0 2 2""#,
            r#"<rect width="1" height="1" fill="red"/>"#,
            tiles,
        ),
        (
            // Tiles start at (10, 5), and with them their contents: the text
            // does not say so for contents in user space, but every renderer
            // has it this way.
            "pattern moved",
            r#"x="10" y="5" width="20" height="20" patternUnits="userSpaceOnUse""#,
            square,
            "15,10 #ff0000; 5,10 none; 15,20 none; 35,30 #ff0000; 95,90 #ff0000",
        ),
        (
            "pattern transformed",
            r#"width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="scale(2)""#,
            r#"<rect width="5" height="5" fill="red"/>"#,
            tiles,
        ),
        // What leaves the tile is cut off.
        (
            "pattern overflow",
            r#"width="20" height="20" patternUnits="userSpaceOnUse""#,
            r#"<rect width="10" height="10" fill="red"/><rect x="25" y="5" width="50" height="50" fill="blue"/>"#,
            tiles,
        ),
        // "A value of zero disables rendering of the element (i.e., no paint
        // is applied)."
        (
            "pattern of no width",
            r#"width="0" height="20" patternUnits="userSpaceOnUse""#,
            square,
            "5,5 none; 50,50 none",
        ),
        ("pattern without a size", "", square, "5,5 none; 50,50 none"),
    ] {
        let body = format!(
            r#"<pattern id="p" {attributes}>{content}</pattern><rect width="100" height="100" fill="url(#p)"/>"#
        );
        draw(name, &body, probes);
    }
    draw_all(&[
        (
            "pattern by reference",
            r##"<pattern id="a" width="20" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="10" fill="red"/></pattern><pattern id="p" xlink:href="#a"/>
            <rect width="100" height="100" fill="url(#p)"/>"##,
            tiles,
        ),
        (
            "pattern half opaque",
            r#"<pattern id="p" width="20" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="10" fill="red"/></pattern>
            <rect width="100" height="100" fill="url(#p)" opacity="0.5"/>"#,
            "5,5 #ff000080; 15,5 none",
        ),
    ]);
}

#[test]
fn clipping() {
    // Section 14.3.
    let clipped = |clip: &str, more: &str| {
        format!(
            r#"<clipPath id="c" {more}>{clip}</clipPath><rect width="100" height="100" fill="red" clip-path="url(#c)"/>"#
        )
    };
    let inside = "50,50 #ff0000; 23,23 #ff0000; 17,50 none; 83,50 none";
    draw(
        "clip",
        &clipped(r#"<rect x="20" y="20" width="60" height="60"/>"#, ""),
        inside,
    );
    // Only the shape counts: not its paint, stroke or opacity.
    draw(
        "clip ignores paint",
        &clipped(
            r#"<rect x="20" y="20" width="60" height="60" fill="none" stroke="blue" stroke-width="30" opacity="0"/>"#,
            "",
        ),
        inside,
    );
    draw(
        "clip in the box",
        &clipped(
            r#"<rect x="0.2" y="0.2" width="0.6" height="0.6"/>"#,
            r#"clipPathUnits="objectBoundingBox""#,
        ),
        inside,
    );
    draw(
        "clip transformed",
        &clipped(
            r#"<rect width="30" height="30" transform="scale(2)"/>"#,
            r#"transform="translate(20 20)""#,
        ),
        inside,
    );
    // The union of the children; hidden ones do not count.
    draw(
        "clip of several",
        &clipped(
            r#"<rect width="30" height="100"/><rect x="70" width="30" height="100"/><rect width="100" height="100" display="none"/><rect width="100" height="100" visibility="hidden"/>"#,
            "",
        ),
        "15,50 #ff0000; 50,50 none; 85,50 #ff0000",
    );
    // "An empty clipping path will completely clip away the element".
    draw("clip empty", &clipped("", ""), "50,50 none; 5,5 none");
    draw(
        "clip rule",
        &clipped(
            r#"<path clip-rule="evenodd" d="M10 10H90V90H10zM30 30H70V70H30z"/>"#,
            "",
        ),
        "20,50 #ff0000; 50,50 none; 5,5 none",
    );
    draw(
        "clip ignores fill-rule",
        &clipped(
            r#"<path fill-rule="evenodd" d="M10 10H90V90H10zM30 30H70V70H30z"/>"#,
            "",
        ),
        "20,50 #ff0000; 50,50 #ff0000",
    );
    draw_all(&[
        // A clip path may be clipped itself, as a whole and in its children.
        (
            "clip of a clip",
            r#"<clipPath id="a"><rect width="50" height="100"/></clipPath><clipPath id="c" clip-path="url(#a)"><rect y="50" width="100" height="50"/></clipPath>
            <rect width="100" height="100" fill="red" clip-path="url(#c)"/>"#,
            "25,75 #ff0000; 75,75 none; 25,25 none",
        ),
        (
            "clip with use",
            r##"<defs><circle id="o" cx="50" cy="50" r="30"/></defs><clipPath id="c"><use xlink:href="#o"/></clipPath><rect width="100" height="100" fill="red" clip-path="url(#c)"/>"##,
            "50,50 #ff0000; 26,26 none; 50,23 #ff0000",
        ),
        // On a group, in the units of the element that is clipped.
        (
            "clip of a group",
            r#"<clipPath id="c"><rect width="20" height="20"/></clipPath><g transform="translate(40,40)" clip-path="url(#c)"><rect x="-40" y="-40" width="60" height="60" fill="red"/><rect x="10" width="90" height="90" fill="blue"/></g>"#,
            "42,42 #ff0000; 57,57 #0000ff; 38,45 none; 63,50 none",
        ),
        (
            "clip by a style",
            r#"<style>.k{clip-path:url(#c)}</style><clipPath id="c"><rect width="50" height="100"/></clipPath><rect class="k" width="100" height="100" fill="red"/>"#,
            "25,50 #ff0000; 75,50 none",
        ),
    ]);
}

#[test]
fn masking() {
    // Section 14.4: the alpha is that of the mask times its luminance, by the
    // coefficients of linear 'feColorMatrix' luminanceToAlpha on sRGB values:
    // 0.2125, 0.7154, 0.0721.
    let masked = |content: &str, more: &str| {
        format!(
            r#"<mask id="m" {more}>{content}</mask><rect width="100" height="100" fill="red" mask="url(#m)"/>"#
        )
    };
    let user = r#"maskUnits="userSpaceOnUse" x="0" y="0" width="100" height="100""#;
    draw(
        "mask",
        &masked(
            r#"<rect width="25" height="100" fill="white"/><rect x="25" width="25" height="100" fill="black"/>
            <rect x="50" width="25" height="100" fill="white" fill-opacity="0.5"/>"#,
            user,
        ),
        "12,50 #ff0000; 37,50 none; 62,50 #ff000080; 87,50 none",
    );
    draw(
        "mask luminance",
        &masked(
            r##"<rect width="25" height="100" fill="red"/><rect x="25" width="25" height="100" fill="lime"/>
            <rect x="50" width="25" height="100" fill="blue"/><rect x="75" width="25" height="100" fill="#808080"/>"##,
            user,
        ),
        "12,50 #ff000036; 37,50 #ff0000b6; 62,50 #ff000012; 87,50 #ff000080",
    );
    // The region is the box and a tenth of it around, or as given.
    draw(
        "mask region",
        &masked(
            r#"<rect width="100" height="100" fill="white"/>"#,
            r#"x="0.25" y="0.25" width="0.5" height="0.5""#,
        ),
        "50,50 #ff0000; 27,27 #ff0000; 22,50 none; 78,50 none",
    );
    draw(
        "mask contents in the box",
        &masked(
            r#"<rect width="0.5" height="1" fill="white"/>"#,
            r#"maskContentUnits="objectBoundingBox""#,
        ),
        "25,50 #ff0000; 75,50 none",
    );
    draw_all(&[
        (
            "mask default region",
            r#"<mask id="m"><rect width="100" height="100" fill="white"/></mask><g mask="url(#m)"><rect x="40" y="40" width="20" height="20" fill="red"/></g>"#,
            "50,50 #ff0000; 42,42 #ff0000",
        ),
        (
            "mask of a group",
            r#"<mask id="m" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="100" height="50" fill="white"/></mask>
            <g mask="url(#m)"><rect width="60" height="100" fill="red"/><rect x="40" width="60" height="100" fill="blue"/></g>"#,
            "20,25 #ff0000; 50,25 #0000ff; 50,75 none",
        ),
        // SVG 2: 'mask-type' alpha takes the alpha alone.
        (
            "mask empty",
            r#"<mask id="m"/><rect width="100" height="100" fill="red" mask="url(#m)"/>"#,
            "50,50 none",
        ),
        // Group opacity, clip and mask together.
        (
            "mask, clip and opacity",
            r#"<mask id="m" maskUnits="userSpaceOnUse" width="100" height="100"><rect width="100" height="50" fill="white"/></mask><clipPath id="c"><rect width="50" height="100"/></clipPath>
            <rect width="100" height="100" fill="red" mask="url(#m)" clip-path="url(#c)" opacity="0.5"/>"#,
            "25,25 #ff000080; 75,25 none; 25,75 none",
        ),
    ]);
}

#[test]
fn markers() {
    // Section 11.6. A marker of 10 x 10 units on a line of width 2, so 20 x 20
    // by default ('markerUnits' strokeWidth, size 3 unless given).
    let marked = |marker: &str, line: &str| {
        format!(
            r#"<marker id="m" {marker}><rect width="10" height="10" fill="red"/></marker><path d="{line}" fill="none" stroke="blue" stroke-width="2" marker-end="url(#m)"/>"#
        )
    };
    draw(
        "marker at the end",
        &marked(r#"markerWidth="10" markerHeight="10""#, "M10 50H50"),
        "52,52 #ff0000; 67,67 #ff0000; 73,60 none; 47,55 none; 60,47 none",
    );
    draw(
        "marker reference point",
        &marked(
            r#"markerWidth="10" markerHeight="10" refX="5" refY="5""#,
            "M10 50H50",
        ),
        "42,42 #ff0000; 57,57 #ff0000; 63,50 none",
    );
    draw(
        "marker in user space",
        &marked(
            r#"markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse""#,
            "M10 50H50",
        ),
        "52,52 #ff0000; 57,57 #ff0000; 63,55 none",
    );
    draw(
        "marker default size",
        &marked("", "M10 50H50"),
        "52,52 #ff0000; 54,54 #ff0000; 58,55 none",
    );
    draw(
        "marker with a view box",
        &marked(
            r#"markerWidth="10" markerHeight="10" viewBox="0 0 20 20" refX="10" refY="10""#,
            "M10 50H50",
        ),
        // Scaled by 20 / 20: the reference (10, 10) lies at the end.
        "42,42 #ff0000; 47,47 #ff0000; 53,53 none",
    );
    // Turned with the direction of the line, here downwards.
    draw(
        "marker auto",
        &marked(
            r#"markerWidth="10" markerHeight="10" orient="auto""#,
            "M50 10V50",
        ),
        "48,52 #ff0000; 33,67 #ff0000; 55,60 none",
    );
    draw(
        "marker angle",
        &marked(
            r#"markerWidth="10" markerHeight="10" orient="90""#,
            "M10 50H50",
        ),
        "48,52 #ff0000; 33,67 #ff0000; 55,60 none",
    );
    let three = r#"<marker id="s" markerUnits="userSpaceOnUse" markerWidth="10" markerHeight="10" refX="5" refY="5"><rect width="10" height="10" fill="red"/></marker>
        <marker id="n" markerUnits="userSpaceOnUse" markerWidth="10" markerHeight="10" refX="5" refY="5"><rect width="10" height="10" fill="lime"/></marker>
        <marker id="e" markerUnits="userSpaceOnUse" markerWidth="10" markerHeight="10" refX="5" refY="5"><rect width="10" height="10" fill="blue"/></marker>"#;
    let use_all = r#"fill="none" stroke="black" marker-start="url(#s)" marker-mid="url(#n)" marker-end="url(#e)""#;
    draw(
        "markers on every vertex",
        &format!(r#"{three}<polyline points="10,10 90,10 90,90 10,90" {use_all}/>"#),
        "7,13 #ff0000; 87,13 #00ff00; 87,87 #00ff00; 13,87 #0000ff",
    );
    draw(
        "markers on lines and polygons",
        &format!(
            r#"{three}<line x1="10" y1="20" x2="90" y2="20" {use_all}/><polygon points="20,50 80,50 50,90" {use_all}/>"#
        ),
        // The end of a polygon is its start again: the end marker is on top.
        "7,23 #ff0000; 87,17 #0000ff; 17,53 #0000ff; 83,47 #00ff00; 47,93 #00ff00",
    );
    draw(
        "marker property",
        &format!(
            r#"{three}<path d="M10 50H50H90" style="marker:url(#n)"/><rect x="20" y="70" width="60" height="20" {use_all}/>"#
        ),
        "7,53 #00ff00; 47,53 #00ff00; 87,53 #00ff00",
    );
}

#[test]
fn filters() {
    // Chapter 15. The region is the box and a tenth around it, unless given.
    // Flat areas only; sRGB arithmetic where the numbers would differ.
    let filtered = |primitives: &str| {
        format!(
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100" color-interpolation-filters="sRGB">{primitives}</filter>
            <rect x="20" y="20" width="40" height="40" fill="red" filter="url(#f)"/>"#
        )
    };
    for (name, primitives, probes) in [
        (
            "offset",
            r#"<feOffset dx="30" dy="10"/>"#,
            "52,32 #ff0000; 87,67 #ff0000; 47,40 none; 25,25 none",
        ),
        (
            "flood",
            r#"<feFlood flood-color="lime" flood-opacity="0.5"/>"#,
            "2,2 #00ff0080; 97,97 #00ff0080",
        ),
        (
            "flood in a region",
            r#"<feFlood x="10" y="10" width="20" height="20" flood-color="blue"/>"#,
            "12,12 #0000ff; 27,27 #0000ff; 33,20 none; 50,50 none",
        ),
        (
            "merge",
            r#"<feFlood x="0" y="0" width="30" height="100" flood-color="blue" result="b"/><feMerge><feMergeNode in="SourceGraphic"/><feMergeNode in="b"/></feMerge>"#,
            "10,10 #0000ff; 25,40 #0000ff; 40,40 #ff0000; 70,40 none",
        ),
        // Composite operators: the flood is the first input, left half.
        (
            "composite in",
            r#"<feFlood x="0" y="0" width="40" height="100" flood-color="blue"/><feComposite operator="in" in2="SourceGraphic"/>"#,
            "30,40 #0000ff; 50,40 none; 10,40 none",
        ),
        (
            "composite out",
            r#"<feFlood x="0" y="0" width="40" height="100" flood-color="blue"/><feComposite operator="out" in2="SourceGraphic"/>"#,
            "10,40 #0000ff; 30,40 none; 50,40 none",
        ),
        (
            "composite atop",
            r#"<feFlood x="0" y="0" width="40" height="100" flood-color="blue"/><feComposite operator="atop" in2="SourceGraphic"/>"#,
            "10,40 none; 30,40 #0000ff; 50,40 #ff0000",
        ),
        (
            "composite xor",
            r#"<feFlood x="0" y="0" width="40" height="100" flood-color="blue"/><feComposite operator="xor" in2="SourceGraphic"/>"#,
            "10,40 #0000ff; 30,40 none; 50,40 #ff0000",
        ),
        (
            "composite arithmetic",
            // k2 = k3 = 0.5: the mean of both, premultiplied.
            r#"<feFlood flood-color="blue"/><feComposite operator="arithmetic" k2="0.5" k3="0.5" in2="SourceGraphic"/>"#,
            "40,40 #800080; 80,80 #0000ff80",
        ),
        (
            "matrix",
            r#"<feColorMatrix values="0 0 0 0 0  1 0 0 0 0  0 0 0 0 0.5  0 0 0 1 0"/>"#,
            "40,40 #00ff80; 80,80 none",
        ),
        (
            "matrix saturate",
            // Red without saturation: 0.213 in every channel.
            r#"<feColorMatrix type="saturate" values="0"/>"#,
            "40,40 #363636",
        ),
        (
            "matrix hue",
            // 15.10 at 180 degrees: 0.213 - 0.787, 0.213 + 0.213, 0.213 + 0.213.
            r#"<feColorMatrix type="hueRotate" values="180"/>"#,
            "40,40 #006d6d",
        ),
        (
            "matrix luminance",
            r#"<feColorMatrix type="luminanceToAlpha"/>"#,
            "40,40 #00000036; 80,80 none",
        ),
        (
            "transfer functions",
            // 1 - v; a table through 0.25 at v = 0; one of the steps 0.2, 0.6.
            r#"<feComponentTransfer><feFuncR type="linear" slope="-1" intercept="1"/><feFuncG type="table" tableValues="0.25 0.5"/><feFuncB type="discrete" tableValues="0.6 0.2"/></feComponentTransfer>"#,
            "40,40 #004099",
        ),
        (
            "transfer gamma",
            r##"<feFlood flood-color="#808080"/><feComponentTransfer><feFuncR type="gamma" amplitude="1" exponent="2" offset="0.1"/><feFuncA type="linear" slope="0.5"/></feComponentTransfer>"##,
            // (128 / 255)^2 + 0.1 = 0.352.
            "40,40 #5a808080",
        ),
        (
            "blend multiply",
            r#"<feFlood flood-color="yellow"/><feBlend mode="multiply" in2="SourceGraphic"/>"#,
            "40,40 #ff0000; 80,80 #ffff00",
        ),
        (
            "blend screen",
            r##"<feFlood flood-color="#008040"/><feBlend mode="screen" in2="SourceGraphic"/>"##,
            "40,40 #ff8040",
        ),
        (
            "blend darken and lighten",
            r##"<feFlood flood-color="#804020" result="a"/><feBlend mode="darken" in2="SourceGraphic" result="d"/><feBlend mode="lighten" in="a" in2="d"/>"##,
            // darken: 80 00 00; lighten with 80 40 20: 80 40 20.
            "40,40 #804020",
        ),
        (
            "dilate",
            r#"<feMorphology operator="dilate" radius="10 5"/>"#,
            "12,17 #ff0000; 68,63 #ff0000; 7,40 none; 40,12 none",
        ),
        (
            "erode",
            r#"<feMorphology operator="erode" radius="10"/>"#,
            "32,32 #ff0000; 47,47 #ff0000; 27,40 none",
        ),
        (
            "tile",
            r#"<feFlood x="0" y="0" width="10" height="10" flood-color="blue" result="c"/><feOffset x="0" y="0" width="20" height="20"/><feTile/>"#,
            "5,5 #0000ff; 15,5 none; 25,25 #0000ff; 85,45 #0000ff; 95,45 none",
        ),
        // Far inside a blur nothing changes, far outside there is nothing.
        (
            "blur",
            r#"<feGaussianBlur stdDeviation="3"/>"#,
            "40,40 #ff0000; 80,80 none; 5,40 none",
        ),
        (
            "blur of nothing",
            r#"<feGaussianBlur stdDeviation="0"/>"#,
            "22,22 #ff0000; 57,57 #ff0000; 63,40 none",
        ),
        // At a straight edge half is left.
        (
            "blur on one axis",
            r#"<feGaussianBlur stdDeviation="4 0"/>"#,
            "40,22 #ff0000; 40,17 none",
        ),
        (
            "source alpha",
            r#"<feOffset in="SourceAlpha" dx="0"/>"#,
            "40,40 #000000; 80,80 none",
        ),
        (
            "named results",
            r#"<feOffset in="SourceGraphic" dx="30" result="moved"/><feFlood flood-color="blue" result="moved2"/><feMerge><feMergeNode in="moved"/></feMerge>"#,
            "80,40 #ff0000; 30,40 none",
        ),
        // Filter Effects, taken up by SVG 2.
        (
            "drop shadow",
            r#"<feDropShadow dx="25" dy="25" stdDeviation="0" flood-color="blue"/>"#,
            "40,40 #ff0000; 80,80 #0000ff; 70,30 none",
        ),
        // A flat surface lit from straight above: kd * colour.
        (
            "lighting",
            r##"<feDiffuseLighting diffuseConstant="0.5" lighting-color="#ff8000"><feDistantLight azimuth="0" elevation="90"/></feDiffuseLighting>"##,
            "40,40 #804000; 80,80 #804000",
        ),
        // Every element of a kernel of ones, divided by their sum.
        (
            "convolution",
            r#"<feConvolveMatrix order="3" kernelMatrix="1 1 1 1 1 1 1 1 1"/>"#,
            "40,40 #ff0000; 80,80 none",
        ),
        // No primitives: SVG 1.1 has the element vanish (15.1 of SVG 1.1:
        // "A ... reference to an empty 'filter' element ... disables rendering").
        ("nothing", "", "40,40 none"),
    ] {
        let name = format!("filter {name}");
        whole_within(
            &name,
            &wrapped(&filtered(primitives)),
            (100, 100),
            probes,
            3,
        );
    }
    draw_all(&[
        (
            "filter default region",
            r#"<filter id="f"><feFlood flood-color="blue"/></filter><rect x="20" y="20" width="50" height="50" filter="url(#f)"/>"#,
            "17,17 #0000ff; 73,73 #0000ff; 12,40 none; 78,40 none",
        ),
        // 'linearRGB' is the default: half of 1 in linear light is 188.
        (
            "filter in linear light",
            r#"<filter id="f" x="0" y="0" width="1" height="1"><feColorMatrix values="0.5 0 0 0 0  0 1 0 0 0  0 0 1 0 0  0 0 0 1 0"/></filter><rect width="100" height="100" fill="red" filter="url(#f)"/>"#,
            "50,50 #bc0000",
        ),
        (
            "filter on a group",
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feOffset dx="50"/></filter><g filter="url(#f)"><rect width="20" height="20" fill="red"/><rect y="50" width="20" height="20" fill="blue"/></g>"#,
            "60,10 #ff0000; 60,60 #0000ff; 10,10 none",
        ),
    ]);
}

#[test]
fn text_does_not_disturb_the_rest() {
    // Glyphs depend on the fonts of the system, so only where ink may be is
    // known: near the baseline, in the colour of the text.
    let body = r##"<rect width="100" height="20" fill="red"/><text x="50" y="60" font-size="20" text-anchor="middle" fill="#0000ff" font-family="sans-serif">HHH</text>
        <text x="10" y="90" font-size="8"><tspan>a</tspan><tspan dx="3" fill="lime">b</tspan></text><text/>"##;
    let picture = render("svg text", wrapped(body).as_bytes(), 1.0);
    let image = &picture;
    compare(
        "svg text",
        image,
        (100, 100),
        "50,10 #ff0000; 50,30 none; 5,55 none; 95,55 none; 50,72 none",
        2,
    );
    for (at, &pixel) in image.pixels.iter().enumerate() {
        let y = at as u32 / image.width * 100 / image.height;
        if (40..65).contains(&y) {
            let [_, r, g, _] = pixel.to_be_bytes();
            assert!(r <= 2 && g <= 2, "text in another colour: {pixel:08x}");
        }
    }
}

pub fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for group in bytes.chunks(3) {
        let mut three = [0; 3];
        three[..group.len()].copy_from_slice(group);
        let value = u32::from_be_bytes([0, three[0], three[1], three[2]]);
        for at in 0..4 {
            out.push(if at > group.len() {
                '='
            } else {
                char::from(DIGITS[(value >> (18 - 6 * at) & 63) as usize])
            });
        }
    }
    out
}

/// A PNG of 40 x 40 pixels, red above and lime below.
pub fn small_png() -> Vec<u8> {
    let row = |color: [u8; 4]| [&[0u8][..], &color.repeat(40)].concat();
    let rows = [
        row([255, 0, 0, 255]).repeat(20),
        row([0, 255, 0, 255]).repeat(20),
    ];
    png(&[
        ihdr(40, 40, 8, RGBA, 0),
        png_chunk(b"IDAT", &zlib(&rows.concat())),
    ])
}

#[test]
fn pictures_inside() {
    // Section 5.7: "Conforming SVG viewers need to support at least PNG, JPEG
    // and SVG format files", fitted by 'preserveAspectRatio': a square in
    // 100 x 50 takes the middle 50.
    let png = format!("data:image/png;base64,{}", base64(&small_png()));
    let jpeg = format!("data:image/jpeg;base64,{}", base64(&data("jpeg_1x1.jpg")));
    let inner = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="blue"/></svg>"#;
    let svg = format!("data:image/svg+xml;base64,{}", base64(inner.as_bytes()));
    let image = |href: &str, more: &str| {
        format!(r#"<image x="0" y="25" width="100" height="50" xlink:href="{href}" {more}/>"#)
    };
    let fitted = "50,30 #ff0000; 50,70 #00ff00; 20,50 none; 80,50 none; 50,20 none; 28,30 #ff0000";
    draw("image png", &image(&png, ""), fitted);
    // Line breaks in the data, as editors write them.
    let (left, right) = png.split_at(png.len() / 2);
    draw(
        "image png broken lines",
        &image(&format!("{left}\n  {right}"), ""),
        fitted,
    );
    draw(
        "image left",
        &image(&png, r#"preserveAspectRatio="xMinYMid""#),
        "5,30 #ff0000; 45,70 #00ff00; 55,50 none",
    );
    draw(
        "image stretched",
        &image(&png, r#"preserveAspectRatio="none""#),
        "5,30 #ff0000; 95,70 #00ff00; 50,20 none; 50,80 none",
    );
    // Cut off at its viewport: 100 x 100 around the middle.
    draw(
        "image slice",
        &image(&png, r#"preserveAspectRatio="xMidYMid slice""#),
        "5,30 #ff0000; 95,70 #00ff00; 50,20 none; 50,80 none",
    );
    draw(
        "image opacity and transform",
        &image(&png, r#"opacity="0.5" transform="rotate(180 50 50)""#),
        "50,70 #ff000080; 50,30 #00ff0080; 20,50 none",
    );
    draw("image svg", &image(&svg, ""), "50,30 #0000ff; 20,50 none");
    let color = expected("jpeg_1x1.png").pixels[0];
    let hex = format!(
        "50,50 #{:02x}{:02x}{:02x}; 20,50 none",
        color[0], color[1], color[2]
    );
    draw("image jpeg", &image(&jpeg, ""), &hex);
    draw(
        "image of no size",
        &format!(r#"<image width="0" height="50" xlink:href="{png}"/>"#),
        "5,5 none; 50,25 none",
    );
}

#[test]
fn other_files_are_not_read() {
    // SVG 2 section 2.3.1, the secure static mode for pictures: no references
    // to other files. The rest is still drawn.
    let outside =
        std::env::temp_dir().join(format!("crystal-image-{}-inside.png", std::process::id()));
    std::fs::write(&outside, small_png()).unwrap();
    let path = outside.display();
    let results: Vec<_> = [
        path.to_string(),
        format!("file://{path}"),
        "http://example.org/a.png".to_owned(),
        String::new(),
        "data:image/png;base64,!!!!".to_owned(),
        "data:,".to_owned(),
    ]
    .into_iter()
    .map(|href| {
        let body = format!(
            r#"<image width="100" height="50" xlink:href="{href}"/><image width="100" height="50" href="{href}"/><rect y="50" width="100" height="50" fill="blue"/>"#
        );
        let image = decode_svg(wrapped(&body).as_bytes(), |_| 1.0, MAX_PIXELS);
        (href, image)
    })
    .collect();
    std::fs::remove_file(&outside).unwrap();
    for (href, image) in results {
        let name = format!("svg image {href}");
        let image = image.unwrap_or_else(|error| panic!("{name}: {error}"));
        compare(&name, &image, (100, 100), "50,25 none; 50,75 #0000ff", 2);
    }
}

#[test]
fn paint_order() {
    // SVG 2 section 13.8.
    draw_all(&[
        (
            "paint order stroke first",
            r#"<rect x="30" y="30" width="40" height="40" fill="blue" stroke="red" stroke-width="20" paint-order="stroke"/>"#,
            "25,50 #ff0000; 35,50 #0000ff; 50,50 #0000ff",
        ),
        (
            "paint order normal",
            r#"<rect x="30" y="30" width="40" height="40" fill="blue" stroke="red" stroke-width="20" style="paint-order:normal"/>"#,
            "25,50 #ff0000; 35,50 #ff0000; 50,50 #0000ff",
        ),
    ]);
}

#[test]
fn xml() {
    // XML 1.0 around the drawing.
    let red = r#"<rect width="100" height="100" fill="red"/>"#;
    let open = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">"#;
    let probe = "50,50 #ff0000; 3,97 #ff0000";
    for (name, text) in [
        ("declaration", format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n{open}{red}</svg>")),
        (
            "doctype",
            format!("<?xml version='1.0'?><!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">{open}{red}</svg>"),
        ),
        ("byte order mark", format!("\u{feff}{open}{red}</svg>")),
        (
            "comments and instructions",
            format!("<!-- <svg> --><?a b?>{open}<!-- > - --><?x <rect/> ?>{red}<!----></svg><!-- end -->\n"),
        ),
        (
            "single quotes and spaces",
            "<svg\n xmlns = 'http://www.w3.org/2000/svg'\twidth='100' height = \"100\" ><rect width='100'\n\nheight='100' fill='red' ></rect ></svg >".to_owned(),
        ),
        (
            "prefix",
            r#"<s:svg xmlns:s="http://www.w3.org/2000/svg" width="100" height="100"><s:rect width="100" height="100" fill="red"/></s:svg>"#.to_owned(),
        ),
        (
            "character references",
            format!("{open}<rect width=\"&#49;&#x30;0\" height=\"100\" fill=\"&#114;ed\"/>&lt;&amp;&gt;&quot;&apos;</svg>"),
        ),
        // Illustrator writes its namespaces as entities of the document.
        (
            "entities",
            "<!DOCTYPE svg [<!ENTITY ns \"http://www.w3.org/2000/svg\"> <!ENTITY c 'red'><!ENTITY r '<rect width=\"100\" height=\"100\" fill=\"&c;\"/>'>]><svg xmlns=\"&ns;\" width=\"100\" height=\"100\">&r;</svg>".to_owned(),
        ),
        ("CDATA", format!("{open}<![CDATA[<rect/>]]>{red}</svg>")),
        ("foreign attributes", format!("{open}<rect xmlns:i=\"http://example.org/i\" i:fill=\"blue\" i:width=\"1\" width=\"100\" height=\"100\" fill=\"red\"/></svg>")),
    ] {
        whole(&format!("xml {name}"), &text, (100, 100), probe);
    }
    // Entities that grow without bound, and to themselves.
    let mut bomb = String::from("<!DOCTYPE svg [<!ENTITY a \"aaaaaaaaaa\">");
    for letter in 'b'..='n' {
        let before = char::from_u32(u32::from(letter) - 1).unwrap();
        bomb += &format!(
            "<!ENTITY {letter} \"{}\">",
            format!("&{before};").repeat(10)
        );
    }
    bomb += &format!("]>{open}&n;{red}</svg>");
    let _ = decode_svg(bomb.as_bytes(), |_| 1.0, MAX_PIXELS);
    let own =
        format!("<!DOCTYPE svg [<!ENTITY a \"&b;\"><!ENTITY b \"&a;\">]>{open}&a;{red}</svg>");
    let _ = decode_svg(own.as_bytes(), |_| 1.0, MAX_PIXELS);
    // An entity from outside is not fetched.
    let outside =
        format!("<!DOCTYPE svg [<!ENTITY x SYSTEM \"file:///etc/passwd\">]>{open}&x;{red}</svg>");
    let _ = decode_svg(outside.as_bytes(), |_| 1.0, MAX_PIXELS);
}

#[test]
fn broken_documents() {
    for text in [
        "",
        "<svg",
        "<html xmlns=\"http://www.w3.org/1999/xhtml\"><svg/></html>",
        "plain text",
    ] {
        refused(&format!("svg {text:?}"), text.as_bytes());
    }
    let open = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">"#;
    for (name, body) in [
        ("not closed", "<rect width=\"100\" height=\"100\">"),
        ("crossed", "<g><rect></g></rect></svg>"),
        ("attribute twice", "<rect width=\"1\" width=\"2\"/></svg>"),
        (
            "bad entity",
            "<rect width=\"&nope;\"/>&#xffffffff;&#0;</svg>",
        ),
        ("less-than in a value", "<rect width=\"<\"/></svg>"),
        (
            "negative width",
            "<rect width=\"-5\" height=\"9\"/><circle r=\"-1\"/></svg>",
        ),
        (
            "odd points",
            "<polygon points=\"1,2 3\"/><polyline points=\"x\"/></svg>",
        ),
        (
            "wild numbers",
            "<rect width=\"1e999\" height=\"nan\" x=\"-1e308\" y=\"1e308\"/><path d=\"M1e308 1e308L-1e308-1e308\" stroke=\"red\" stroke-width=\"1e300\"/></svg>",
        ),
        (
            "wild transform",
            "<rect width=\"9\" height=\"9\" transform=\"scale(1e200) rotate(1e300) matrix(1 2 3)\"/></svg>",
        ),
        (
            "tiny dashes",
            "<path d=\"M0 0H1e9\" stroke=\"red\" stroke-dasharray=\"1e-9\"/></svg>",
        ),
        (
            "wild blur",
            "<filter id=\"f\"><feGaussianBlur stdDeviation=\"1e30\"/><feMorphology radius=\"1e9\"/></filter><rect width=\"9\" height=\"9\" filter=\"url(#f)\"/></svg>",
        ),
        (
            "tiny pattern",
            "<pattern id=\"p\" width=\"1e-9\" height=\"1e-9\" patternUnits=\"userSpaceOnUse\"><rect width=\"1\" height=\"1\"/></pattern><rect width=\"100\" height=\"100\" fill=\"url(#p)\"/></svg>",
        ),
    ] {
        survives(&format!("svg {name}"), format!("{open}{body}").as_bytes());
    }
    for attributes in [
        "width=\"0\" height=\"0\"",
        "width=\"-1\" height=\"5\"",
        "width=\"1e30\" height=\"1e30\"",
        "width=\"1e-30\" height=\"1e30\"",
        "width=\"nan\" height=\"inf\"",
        "viewBox=\"0 0 0 0\"",
        "viewBox=\"0 0 -5 5\"",
        "viewBox=\"0 0 1e-300 1e300\"",
        "viewBox=\"0 0\"",
        "",
    ] {
        let text = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" {attributes}><rect width=\"1\" height=\"1\"/></svg>"
        );
        survives(&format!("svg {attributes}"), text.as_bytes());
    }
}

/// Runs on a thread, so that a hang or a stack overflow of deep nesting shows
/// as a failure of its own.
#[track_caller]
fn ends_in_time(name: &str, text: String) {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(2 << 20) // what Rust gives a thread by default
        .spawn(move || {
            let _ = decode_svg(text.as_bytes(), |_| 1.0, 1 << 16);
            let _ = send.send(());
        })
        .unwrap();
    let limit = std::time::Duration::from_secs(20);
    assert!(
        receive.recv_timeout(limit).is_ok(),
        "{name}: no end in {limit:?}"
    );
}

#[test]
fn loops_and_bombs() {
    // F.2: circular references are errors; here they must only end.
    for (name, body) in [
        (
            "use of itself",
            r##"<g id="a"><use xlink:href="#a"/><rect width="9" height="9"/></g>"##,
        ),
        (
            "use in a circle",
            r##"<g id="a"><use xlink:href="#b"/></g><g id="b"><use xlink:href="#a"/></g>"##,
        ),
        (
            "pattern of itself",
            r##"<pattern id="p" width="5" height="5" patternUnits="userSpaceOnUse"><rect width="9" height="9" fill="url(#p)"/></pattern><rect width="99" height="99" fill="url(#p)"/>"##,
        ),
        (
            "gradient of itself",
            r##"<linearGradient id="g" xlink:href="#h"/><linearGradient id="h" xlink:href="#g"/><rect width="9" height="9" fill="url(#g)"/>"##,
        ),
        (
            "clip of itself",
            r##"<clipPath id="c" clip-path="url(#c)"><rect width="9" height="9" clip-path="url(#c)"/></clipPath><rect width="9" height="9" clip-path="url(#c)"/>"##,
        ),
        (
            "mask of itself",
            r##"<mask id="m" mask="url(#m)"><rect width="9" height="9" mask="url(#m)"/></mask><rect width="9" height="9" mask="url(#m)"/>"##,
        ),
        (
            "marker of itself",
            r##"<marker id="k"><path d="M0 0H9" marker-end="url(#k)"/></marker><path d="M0 0H9" marker-end="url(#k)"/>"##,
        ),
        (
            "filter image of itself",
            r##"<filter id="f"><feImage xlink:href="#r"/></filter><rect id="r" width="9" height="9" filter="url(#f)"/>"##,
        ),
    ] {
        ends_in_time(name, wrapped(body));
    }
    // Each group uses the one before ten times: 10^12 rectangles.
    let mut body = String::from(r#"<defs><rect id="u0" width="1" height="1"/>"#);
    for at in 1..=12 {
        let uses = format!(r##"<use xlink:href="#u{}"/>"##, at - 1).repeat(10);
        body += &format!(r#"<g id="u{at}">{uses}</g>"#);
    }
    body += r##"</defs><use xlink:href="#u12"/>"##;
    ends_in_time("a trillion uses", wrapped(&body));
    let deep = format!("{}{}", "<g>".repeat(50_000), "</g>".repeat(50_000));
    ends_in_time("deep groups", wrapped(&deep));
    let deep = format!(
        "{}<rect width=\"9\" height=\"9\"/>{}",
        "<g opacity=\"0.9\">".repeat(3_000),
        "</g>".repeat(3_000)
    );
    ends_in_time("deep layers", wrapped(&deep));
    let style = format!(
        "<style>{}</style><rect width=\"9\" height=\"9\"/>",
        "a ".repeat(50_000) + "{fill:red}"
    );
    ends_in_time("long selector", wrapped(&style));
}

#[test]
fn truncated_and_flipped() {
    let text = wrapped(
        r##"<style>.a{fill:red}</style><defs><linearGradient id="g"><stop offset="0"/><stop offset="1" stop-color="#fff"/></linearGradient>
        <clipPath id="c"><circle r="20"/></clipPath></defs><path class="a" d="M10 10C20 20 30 5 40 40A5 9 30 1 0 60 60z" stroke="url(#g)" stroke-dasharray="3 1"/>
        <use xlink:href="#c" transform="rotate(30)"/><g opacity=".5" clip-path="url(#c)"><rect width="50%" height="1em"/></g>"##,
    );
    for at in 0..text.len() {
        survives(&format!("svg first {at} bytes"), &text.as_bytes()[..at]);
    }
    let mut random = Random::new(140);
    for round in 0..600 {
        let mut bytes = text.clone().into_bytes();
        for _ in 0..=random.below(3) {
            let at = random.below(bytes.len() as u32) as usize;
            let damage = b"<>&\"'/=; 0-9e.zA\0\xff#";
            bytes[at] = damage[random.below(damage.len() as u32) as usize];
        }
        survives(&format!("svg flipped {round}"), &bytes);
    }
}

/// A gzip member (RFC 1952 section 2.3) with the optional fields `flags` asks
/// for, around `deflate`.
fn gzip(text: &[u8], flags: u8, deflate: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, flags, 1, 2, 3, 4, 0, 3];
    if flags & 4 != 0 {
        out.extend([5, 0, b'A', b'p', 1, 0, 9]); // FEXTRA
    }
    if flags & 8 != 0 {
        out.extend(b"drawing.svg\0"); // FNAME
    }
    if flags & 16 != 0 {
        out.extend(b"a comment\0"); // FCOMMENT
    }
    if flags & 2 != 0 {
        let sum = crate::png_apng::crc(&out);
        out.extend(&sum.to_le_bytes()[..2]); // FHCRC
    }
    out.extend(deflate);
    out.extend(crate::png_apng::crc(text).to_le_bytes());
    out.extend((text.len() as u32).to_le_bytes());
    out
}

#[test]
fn compressed_drawings() {
    // C.2: SVGZ is the drawing in gzip.
    let text = wrapped(r#"<rect x="20" y="20" width="60" height="60" fill="red"/>"#);
    let probes = "50,50 #ff0000; 17,50 none";
    let format = PictureFormat::sniff(&gzip(b"", 0, &[]), Some("svgz"));
    assert!(matches!(format, Some(PictureFormat::Svg)));
    let zlib = zlib(text.as_bytes());
    let stored = &zlib[2..zlib.len() - 4];
    let packed = crate::deflate::packed(text.as_bytes());
    for (name, stream) in [("stored", stored), ("packed", &packed[..])] {
        for flags in [0, 1, 2, 4, 8, 16, 31] {
            let bytes = gzip(text.as_bytes(), flags, stream);
            let name = format!("svgz {name}, flags {flags}");
            let picture = render(&name, &bytes, 1.0);
            compare(&name, &picture, (100, 100), probes, 2);
            assert!(svg_size(&bytes).is_some(), "{name}");
        }
    }
    let good = gzip(text.as_bytes(), 0, &packed);
    for at in 0..good.len() {
        survives("svgz cut", &good[..at]);
    }
    let mut wrong = good.clone();
    wrong[2] = 7;
    refused("svgz method", &wrong);
    refused(
        "svgz of something else",
        &gzip(b"hello", 0, &crate::deflate::packed(b"hello")),
    );
    // A hundred megabytes of spaces in a small file.
    ends_in_time_bytes("svgz bomb", crate::deflate::bomb());
}

#[track_caller]
fn ends_in_time_bytes(name: &str, deflate: Vec<u8>) {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = decode_svg(&gzip(b"", 0, &deflate), |_| 1.0, 1 << 16);
        let _ = send.send(());
    });
    let limit = std::time::Duration::from_secs(60);
    assert!(
        receive.recv_timeout(limit).is_ok(),
        "{name}: no end in {limit:?}"
    );
}

#[test]
fn scale_and_limit() {
    let text = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="30">{}</svg>"#,
        r#"<rect width="30" height="30" fill="red"/>"#
    );
    let bytes = text.as_bytes();
    assert_eq!(svg_size(bytes), Some((60.0, 30.0)));
    assert_eq!(svg_size(b"plain text"), None);
    for (scale, size) in [
        (1.0, (60, 30)),
        (0.5, (30, 15)),
        (2.0, (120, 60)),
        (2.5, (150, 75)),
        (0.1, (6, 3)),
    ] {
        let image = render("scale", bytes, scale);
        assert_eq!((image.width, image.height), size, "{scale}");
        compare("scale", &image, (60, 30), "10,15 #ff0000; 50,15 none", 2);
    }
    // The function is told the drawing's own size.
    let image = decode_svg(
        bytes,
        |size| {
            assert_eq!(size, (60.0, 30.0));
            240.0 / size.0
        },
        MAX_PIXELS,
    )
    .unwrap();
    assert_eq!((image.width, image.height), (240, 120));
    // "Drawings of more than max_pixels are refused."
    assert!(decode_svg(bytes, |_| 1.0, 1800).is_ok());
    assert!(decode_svg(bytes, |_| 1.0, 1799).is_err());
    assert!(decode_svg(bytes, |_| 2.0, 7199).is_err());
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, 1e30, 1e-30] {
        if let Ok(image) = decode_svg(bytes, |_| scale, MAX_PIXELS) {
            assert!(image.pixels.len() <= MAX_PIXELS, "{scale}");
        }
    }
}
