//! SVG text (SVG 1.1 chapter 10, SVG 2 chapter 11, CSS properties).
//!
//! Glyphs come from the fonts of the system, so no picture of them can be
//! known. What the specifications say about their places can: these tests
//! measure the ink of one drawing against that of another.

use crate::svg::*;

/// Drawn this much larger, so that a unit is some pixels.
const SCALE: f32 = 4.0;

/// The ink of a drawing: its edges in units, and how much there is.
#[derive(Clone, Copy, Debug)]
struct Ink {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    area: f64,
}

impl Ink {
    fn width(self) -> f64 {
        self.right - self.left
    }

    fn height(self) -> f64 {
        self.bottom - self.top
    }

    fn moved(self, x: f64, y: f64) -> [f64; 4] {
        [self.left + x, self.top + y, self.right + x, self.bottom + y]
    }
}

fn wide(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="400" height="200" font-family="sans-serif" font-size="20">{body}</svg>"#
    )
}

/// The ink of `body` in the columns from `from` to `to`.
fn ink_between(body: &str, from: f64, to: f64) -> Option<Ink> {
    let image = render(body, wide(body).as_bytes(), SCALE);
    let scale = f64::from(SCALE);
    let mut ink: Option<Ink> = None;
    for (at, pixel) in image.pixels.iter().enumerate() {
        let (x, y) = (at as u32 % image.width, at as u32 / image.width);
        let (x, y) = (f64::from(x) / scale, f64::from(y) / scale);
        if pixel >> 24 < 128 || x < from || x >= to {
            continue;
        }
        let end = 1.0 / scale;
        let ink = ink.get_or_insert(Ink {
            left: x,
            top: y,
            right: x,
            bottom: y,
            area: 0.0,
        });
        ink.left = ink.left.min(x);
        ink.top = ink.top.min(y);
        ink.right = ink.right.max(x + end);
        ink.bottom = ink.bottom.max(y + end);
        ink.area += end * end;
    }
    ink
}

#[track_caller]
fn ink(body: &str) -> Ink {
    ink_between(body, 0.0, 400.0).unwrap_or_else(|| panic!("nothing drawn: {body}"))
}

#[track_caller]
fn near(what: &str, got: f64, want: f64, within: f64) {
    assert!((got - want).abs() <= within, "{what}: {got}, not {want}");
}

/// The same ink, moved by so much.
#[track_caller]
fn same_place(what: &str, got: Ink, base: Ink, by: (f64, f64)) {
    let want = base.moved(by.0, by.1);
    let off = got
        .moved(0.0, 0.0)
        .iter()
        .zip(want)
        .map(|(got, want)| (got - want).abs())
        .fold(0.0, f64::max);
    assert!(off <= 0.6, "{what}: {got:?}, not {want:?}");
    assert!(
        (got.area - base.area).abs() <= base.area * 0.08 + 0.5,
        "{what}: {got:?}, not as much ink as {base:?}"
    );
}

#[test]
fn places() {
    // Section 10.4 and 10.5: x and y give the start of the baseline.
    let base = ink(r#"<text x="50" y="100">HHH</text>"#);
    near("the baseline", base.bottom, 100.0, 0.5);
    assert!(base.left >= 49.5 && base.left < 55.0, "{base:?}");
    assert!((10.0..18.0).contains(&base.height()), "{base:?}");
    for (name, body, by) in [
        ("moved", r#"<text x="80" y="60">HHH</text>"#, (30.0, -40.0)),
        (
            "dx and dy",
            r#"<text x="50" y="100" dx="10" dy="-20">HHH</text>"#,
            (10.0, -20.0),
        ),
        (
            "default place",
            r#"<text transform="translate(50 100)">HHH</text>"#,
            (0.0, 0.0),
        ),
        (
            "tspan",
            r#"<text><tspan x="50" y="100">HHH</tspan></text>"#,
            (0.0, 0.0),
        ),
        (
            "tspan in tspan",
            r#"<text x="0" y="0"><tspan x="50"><tspan y="100">HHH</tspan></tspan></text>"#,
            (0.0, 0.0),
        ),
        (
            "tspan with dx",
            r#"<text x="50" y="100"><tspan dx="7" dy="9">HHH</tspan></text>"#,
            (7.0, 9.0),
        ),
        ("units", r#"<text x="12.5%" y="50%">HHH</text>"#, (0.0, 0.0)),
        (
            "units of the font",
            r#"<text x="2.5em" y="5em">HHH</text>"#,
            (0.0, 0.0),
        ),
        (
            "outer white space",
            "<text x=\"50\" y=\"100\">\n   HHH  \n </text>",
            (0.0, 0.0),
        ),
        (
            "comments",
            r#"<text x="50" y="100">H<!-- x -->H<?y?>H</text>"#,
            (0.0, 0.0),
        ),
        (
            "references",
            r#"<text x="50" y="100">H&#72;&#x48;</text>"#,
            (0.0, 0.0),
        ),
        (
            "CDATA",
            r#"<text x="50" y="100"><![CDATA[HHH]]></text>"#,
            (0.0, 0.0),
        ),
        (
            "titles inside",
            r#"<text x="50" y="100"><title>WWWW</title>HHH<desc>WW</desc></text>"#,
            (0.0, 0.0),
        ),
        (
            "unknown elements inside",
            r#"<text x="50" y="100">HHH<rect width="90" height="90"/></text>"#,
            (0.0, 0.0),
        ),
        (
            "link",
            r##"<text x="50" y="100"><a href="#x">HHH</a></text>"##,
            (0.0, 0.0),
        ),
        (
            "display none inside",
            r#"<text x="50" y="100">H<tspan display="none">WWW</tspan>HH</text>"#,
            (0.0, 0.0),
        ),
        (
            "reuse",
            r##"<defs><text id="t" x="50" y="100">HHH</text></defs><use href="#t" x="5" y="6"/>"##,
            (5.0, 6.0),
        ),
    ] {
        same_place(name, ink(body), base, by);
    }
}

#[test]
fn each_character_its_own_place() {
    // "a list of n <coordinate>s ... for each addressable character".
    let one = |x: f64, y: f64| ink(&format!(r#"<text x="{x}" y="{y}">H</text>"#));
    for (name, body) in [
        (
            "x and y",
            r#"<text x="50 150 250" y="100 80 60">HHH</text>"#,
        ),
        (
            "commas",
            r#"<text x="50,150,250" y="100, 80, 60">HHH</text>"#,
        ),
        (
            "tspans",
            r#"<text y="100"><tspan x="50">H</tspan><tspan x="150" y="80">H</tspan><tspan x="250" y="60">H</tspan></text>"#,
        ),
        // Lists of an ancestor reach into its descendants.
        (
            "list of the parent",
            r#"<text x="50 150 250" y="100 80 60">H<tspan>H</tspan>H</text>"#,
        ),
        (
            "lists of both",
            r#"<text x="50 1 250" y="100 80 60">H<tspan x="150">H</tspan>H</text>"#,
        ),
    ] {
        let body_ink = |from, to| {
            ink_between(body, from, to).unwrap_or_else(|| panic!("{name}: nothing from {from}"))
        };
        same_place(name, body_ink(0.0, 120.0), one(50.0, 100.0), (0.0, 0.0));
        same_place(name, body_ink(120.0, 220.0), one(150.0, 80.0), (0.0, 0.0));
        same_place(name, body_ink(220.0, 400.0), one(250.0, 60.0), (0.0, 0.0));
    }
    // After the last number the text runs on.
    let run = ink(r#"<text x="50" y="100">HH</text>"#);
    let after = ink_between(r#"<text x="5 50" y="100">HHH</text>"#, 40.0, 400.0).unwrap();
    same_place("after the list", after, run, (0.0, 0.0));
    // dx and dy add up along the line.
    let base = ink(r#"<text x="50" y="100">HH</text>"#);
    let apart = ink(r#"<text x="50" y="100" dx="0 30">HH</text>"#);
    near("dx of the second", apart.right, base.right + 30.0, 0.6);
    near("dx of the second, start", apart.left, base.left, 0.3);
    let down = ink(r#"<text x="50" y="100" dy="0 30">HH</text>"#);
    near("dy of the second", down.bottom, 130.0, 0.6);
}

#[test]
fn rotated_characters() {
    // 10.5: each about its own current position; the last goes on for the rest.
    let bar = ink(r#"<text x="50" y="100">l</text>"#);
    for body in [
        r#"<text x="50" y="100" rotate="90">l</text>"#,
        r#"<text x="50" y="100"><tspan rotate="90">l</tspan></text>"#,
    ] {
        let turned = ink(body);
        near("height of a lying l", turned.height(), bar.width(), 0.6);
        near("width of a lying l", turned.width(), bar.height(), 0.6);
        near(
            "start of a lying l",
            turned.left,
            50.0 + (100.0 - bar.bottom),
            0.6,
        );
        near(
            "top of a lying l",
            turned.top,
            100.0 + (bar.left - 50.0),
            0.6,
        );
    }
    let last = ink_between(
        r#"<text x="50 150" y="100" rotate="0 90">lll</text>"#,
        140.0,
        400.0,
    )
    .unwrap();
    assert!(
        last.height() < bar.height() * 0.6,
        "the last rotation goes on: {last:?}"
    );
}

#[test]
fn anchors() {
    // 10.9.1. H is even to left and right, but for its bearings.
    let start = ink(r#"<text x="200" y="100">HHHH</text>"#);
    let advance = start.width() + 2.0 * (start.left - 200.0);
    for (name, body, by) in [
        (
            "start",
            r#"<text x="200" y="100" text-anchor="start">HHHH</text>"#,
            0.0,
        ),
        (
            "middle",
            r#"<text x="200" y="100" text-anchor="middle">HHHH</text>"#,
            -advance / 2.0,
        ),
        (
            "end",
            r#"<text x="200" y="100" text-anchor="end">HHHH</text>"#,
            -advance,
        ),
        (
            "middle by style",
            r#"<g style="text-anchor:middle"><text x="200" y="100">HHHH</text></g>"#,
            -advance / 2.0,
        ),
        // A chunk is everything up to the next absolute position.
        (
            "middle of tspans",
            r#"<text x="200" y="100" text-anchor="middle">HH<tspan fill="red">HH</tspan></text>"#,
            -advance / 2.0,
        ),
        (
            "the anchor of the first character counts",
            r#"<text x="200" y="100" text-anchor="end">HH<tspan text-anchor="start">HH</tspan></text>"#,
            -advance,
        ),
    ] {
        same_place(name, ink(body), start, (by, 0.0));
    }
    // Two chunks, each on its own.
    let body = r#"<text text-anchor="end"><tspan x="100" y="100">HHHH</tspan><tspan x="300" y="100">HHHH</tspan></text>"#;
    same_place(
        "first chunk",
        ink_between(body, 0.0, 200.0).unwrap(),
        start,
        (-100.0 - advance, 0.0),
    );
    same_place(
        "second chunk",
        ink_between(body, 200.0, 400.0).unwrap(),
        start,
        (100.0 - advance, 0.0),
    );
}

#[test]
fn font_properties() {
    let base = ink(r#"<text x="50" y="100">HHH</text>"#);
    for (name, body) in [
        (
            "font-size",
            r#"<text x="50" y="100" font-size="40">HHH</text>"#,
        ),
        (
            "font-size with a unit",
            r#"<text x="50" y="100" style="font-size:40px">HHH</text>"#,
        ),
        (
            "font-size in points",
            r#"<text x="50" y="100" font-size="30pt">HHH</text>"#,
        ),
        (
            "font-size in em",
            r#"<text x="50" y="100" font-size="2em">HHH</text>"#,
        ),
        (
            "font-size in per cent",
            r#"<text x="50" y="100" font-size="200%">HHH</text>"#,
        ),
        (
            "font shorthand",
            r#"<text x="50" y="100" style="font: italic 40px/1.5 sans-serif; font-style:normal">HHH</text>"#,
        ),
        (
            "scaled",
            r#"<text transform="translate(50 100) scale(2)">HHH</text>"#,
        ),
    ] {
        let big = ink(body);
        near(name, big.width(), base.width() * 2.0, 1.2);
        near(name, big.height(), base.height() * 2.0, 1.0);
        near(name, big.bottom, 100.0, 0.5);
    }
    // Keywords: medium is 16, each step larger than the last.
    let size = |value: &str| {
        ink(&format!(
            r#"<text x="50" y="100" font-size="{value}">HHH</text>"#
        ))
        .height()
    };
    let sizes = [
        "xx-small", "x-small", "small", "medium", "large", "x-large", "xx-large",
    ]
    .map(size);
    assert!(sizes.is_sorted_by(|a, b| a < b), "{sizes:?}");
    near("medium", sizes[3], base.height() * 0.8, 0.5);
    assert!(size("smaller") < base.height() - 1.0 && size("larger") > base.height() + 1.0);
    // Heavier has more ink; the same weight in numbers and words is the same.
    let weight = |value: &str| {
        ink(&format!(
            r#"<text x="50" y="100" font-weight="{value}">HHH</text>"#
        ))
    };
    assert!(
        weight("bold").area > base.area * 1.15,
        "bold {:?} and {base:?}",
        weight("bold")
    );
    same_place("700 is bold", weight("700"), weight("bold"), (0.0, 0.0));
    same_place("400 is normal", weight("400"), base, (0.0, 0.0));
    same_place("normal", weight("normal"), base, (0.0, 0.0));
    assert!(weight("bolder").area > base.area * 1.15);
    let inside =
        ink(r#"<g font-weight="bold"><text x="50" y="100" font-weight="lighter">HHH</text></g>"#);
    assert!(
        inside.area < weight("bold").area * 0.95,
        "lighter than bold: {inside:?}"
    );
    // Italics lean: the top of an l is further right than its foot.
    for style in ["italic", "oblique"] {
        let l = ink(&format!(
            r#"<text x="50" y="100" font-size="60" font-style="{style}">l</text>"#
        ));
        let upright = ink(r#"<text x="50" y="100" font-size="60">l</text>"#);
        assert!(
            l.width() > upright.width() + 3.0,
            "{style}: {l:?}, upright {upright:?}"
        );
    }
    // Every character of a monospaced font is as wide as the others.
    let mono = |text: &str| {
        let body = format!(r#"<text x="50" y="100" font-family="monospace">{text}H</text>"#);
        ink_between(&body, 0.0, 400.0).unwrap().right
    };
    near("monospace", mono("iii"), mono("WWW"), 0.6);
    // A family that is not there leaves the next of the list, or a default.
    let listed = ink(r#"<text x="50" y="100" font-family="'No Such Font', monospace">iiiH</text>"#);
    near("the next family", listed.right, mono("iii"), 0.6);
    assert!(ink(r#"<text x="50" y="100" font-family="No Such Font">HHH</text>"#).area > 5.0);
    let small = ink(r#"<text x="50" y="100" style="font-variant:small-caps">H</text>"#);
    near("capitals of small caps", small.height(), base.height(), 0.5);
}

#[test]
fn spacing() {
    // 10.11: letter-spacing between all characters, word-spacing at spaces.
    let base = ink(r#"<text x="50" y="100">HHHH</text>"#);
    for (value, more) in [
        ("5", 5.0),
        ("5px", 5.0),
        ("0.5em", 10.0),
        ("-2", -2.0),
        ("normal", 0.0),
        ("0", 0.0),
    ] {
        let spaced = ink(&format!(
            r#"<text x="50" y="100" letter-spacing="{value}">HHHH</text>"#
        ));
        near(
            &format!("letter-spacing {value}"),
            spaced.width(),
            base.width() + 3.0 * more,
            0.7,
        );
        near(
            &format!("letter-spacing {value}, start"),
            spaced.left,
            base.left,
            0.3,
        );
    }
    let words = ink(r#"<text x="50" y="100">H H H</text>"#);
    for (value, more) in [("12", 12.0), ("0.5em", 10.0), ("normal", 0.0)] {
        let spaced = ink(&format!(
            r#"<text x="50" y="100" style="word-spacing:{value}">H H H</text>"#
        ));
        near(
            &format!("word-spacing {value}"),
            spaced.width(),
            words.width() + 2.0 * more,
            0.7,
        );
    }
    let unspaced = ink(r#"<text x="50" y="100" word-spacing="9">HHHH</text>"#);
    same_place("word-spacing without a space", unspaced, base, (0.0, 0.0));
}

#[test]
fn white_space() {
    // 10.15: by default line ends vanish, tabs become spaces, and runs of
    // spaces one; "preserve" keeps every one.
    let one = ink(r#"<text x="50" y="100">H H</text>"#);
    let none = ink(r#"<text x="50" y="100">HH</text>"#);
    let space = one.width() - none.width();
    assert!(space > 2.0, "{space}");
    for (name, body, spaces) in [
        ("many spaces", "<text x=\"50\" y=\"100\">H    H</text>", 1.0),
        ("a tab", "<text x=\"50\" y=\"100\">H\tH</text>", 1.0),
        (
            "a tab and spaces",
            "<text x=\"50\" y=\"100\">H \t  H</text>",
            1.0,
        ),
        (
            "a line end and spaces",
            "<text x=\"50\" y=\"100\">H \n  H</text>",
            1.0,
        ),
        (
            "a tspan between",
            "<text x=\"50\" y=\"100\">H <tspan> H</tspan></text>",
            1.0,
        ),
        (
            "preserved",
            "<text x=\"50\" y=\"100\" xml:space=\"preserve\">H   H</text>",
            3.0,
        ),
        (
            "preserved line end",
            "<text x=\"50\" y=\"100\" xml:space=\"preserve\">H\nH</text>",
            1.0,
        ),
        (
            "preserved tab",
            "<text x=\"50\" y=\"100\" xml:space=\"preserve\">H\tH</text>",
            1.0,
        ),
        (
            "preserved from outside",
            "<g xml:space=\"preserve\"><text x=\"50\" y=\"100\">H   H</text></g>",
            3.0,
        ),
        (
            "default inside preserved",
            "<g xml:space=\"preserve\"><text x=\"50\" y=\"100\" xml:space=\"default\">H   H</text></g>",
            1.0,
        ),
        (
            "white-space of CSS",
            "<text x=\"50\" y=\"100\" style=\"white-space:pre\">H   H</text>",
            3.0,
        ),
        (
            "no-break spaces",
            "<text x=\"50\" y=\"100\">H&#160;&#160;H</text>",
            2.0,
        ),
    ] {
        near(name, ink(body).width(), none.width() + spaces * space, 0.8);
    }
    let indented = ink("<text x=\"50\" y=\"100\" xml:space=\"preserve\">  H</text>");
    near(
        "preserved at the start",
        indented.left,
        one.left + 2.0 * space,
        0.8,
    );
}

#[test]
fn length_of_text() {
    // 10.4 and 10.5: 'textLength' with the spacing, or the glyphs too.
    let base = ink(r#"<text x="50" y="100">HHHH</text>"#);
    let bearing = base.left - 50.0;
    for (name, body) in [
        (
            "spacing",
            r#"<text x="50" y="100" textLength="200">HHHH</text>"#,
        ),
        (
            "spacing by name",
            r#"<text x="50" y="100" textLength="200" lengthAdjust="spacing">HHHH</text>"#,
        ),
    ] {
        let long = ink(body);
        near(name, long.left, base.left, 0.4);
        near(name, long.height(), base.height(), 0.4);
        near(name, long.area, base.area, base.area * 0.06);
        // Whether the last character gets its share is seen differently.
        let last_gap = (200.0 - base.width()) / 3.0;
        assert!(
            long.right <= 250.5 - bearing && long.right > 250.0 - bearing - last_gap,
            "{name}: {long:?}"
        );
    }
    let stretched =
        ink(r#"<text x="50" y="100" textLength="200" lengthAdjust="spacingAndGlyphs">HHHH</text>"#);
    let factor = 200.0 / (base.width() + 2.0 * bearing);
    near("stretched", stretched.width(), base.width() * factor, 1.5);
    near("stretched, height", stretched.height(), base.height(), 0.4);
    near(
        "stretched, ink",
        stretched.area,
        base.area * factor,
        base.area * factor * 0.1,
    );
    let tight =
        ink(r#"<text x="50" y="100" textLength="30" lengthAdjust="spacingAndGlyphs">HHHH</text>"#);
    assert!(tight.right <= 80.5, "{tight:?}");
    let part = ink(r#"<text x="50" y="100">HH<tspan textLength="150">HH</tspan></text>"#);
    assert!(part.right > 120.0, "{part:?}");
}

#[test]
fn decoration() {
    // 10.12. One line for each keyword, as wide as the text.
    let base = ink(r#"<text x="50" y="100">HHHH</text>"#);
    let line = |value: &str| {
        ink(&format!(
            r#"<text x="50" y="100" text-decoration="{value}">HHHH</text>"#
        ))
    };
    let under = line("underline");
    assert!(under.bottom > 100.3 && under.bottom < 106.0, "{under:?}");
    near("underline, top", under.top, base.top, 0.4);
    assert!(under.width() >= base.width(), "{under:?}");
    let over = line("overline");
    assert!(
        over.top < base.top - 0.3 && over.top > base.top - 8.0,
        "{over:?}"
    );
    near("overline, bottom", over.bottom, 100.0, 0.5);
    let through = line("line-through");
    assert!(through.area > base.area + 1.0, "{through:?} and {base:?}");
    near("line-through, top", through.top, base.top, 0.4);
    near("line-through, bottom", through.bottom, base.bottom, 0.4);
    let all = line("underline overline line-through");
    near("all, bottom", all.bottom, under.bottom, 0.4);
    near("all, top", all.top, over.top, 0.4);
    same_place("none", line("none"), base, (0.0, 0.0));
    // From the parent, over its children; and by a style.
    let parent =
        ink(r#"<text x="50" y="100" style="text-decoration:underline">HH<tspan>HH</tspan></text>"#);
    near("underline of the parent", parent.bottom, under.bottom, 0.4);
    near(
        "underline of the parent, end",
        parent.right,
        under.right,
        0.5,
    );
    // In the paint of the element that asked for it.
    let body = r#"<text x="50" y="100" fill="red" text-decoration="underline"><tspan fill="blue">HHHH</tspan></text>"#;
    let image = render("underline paint", wide(body).as_bytes(), SCALE);
    let below: Vec<u32> = image.pixels
        [(100.0 * SCALE * image.width as f32) as usize + 2 * image.width as usize..]
        .iter()
        .copied()
        .filter(|pixel| pixel >> 24 == 255)
        .collect();
    assert!(
        !below.is_empty() && below.iter().all(|&pixel| pixel == 0xffff_0000),
        "{:x?}",
        below.first()
    );
}

#[test]
fn baselines() {
    // 10.9.2 and CSS Inline: up is positive.
    let base = ink(r#"<text x="50" y="100">H</text>"#);
    let shifted = |attributes: &str| {
        ink(&format!(
            r#"<text x="50" y="100"><tspan {attributes}>H</tspan></text>"#
        ))
    };
    for (attributes, up) in [
        (r#"baseline-shift="5""#, 5.0),
        (r#"baseline-shift="-5px""#, -5.0),
        (r#"baseline-shift="0.5em""#, 10.0),
        (r#"baseline-shift="baseline""#, 0.0),
        (r#"style="baseline-shift:7px""#, 7.0),
        (r#"dominant-baseline="alphabetic""#, 0.0),
        (r#"dominant-baseline="auto""#, 0.0),
    ] {
        same_place(attributes, shifted(attributes), base, (0.0, -up));
    }
    assert!(shifted(r#"baseline-shift="super""#).bottom < 98.0);
    assert!(shifted(r#"baseline-shift="sub""#).bottom > 100.8);
    let nested = ink(
        r#"<text x="50" y="100"><tspan baseline-shift="5"><tspan baseline-shift="6">H</tspan></tspan></text>"#,
    );
    same_place("shifts nest", nested, base, (0.0, -11.0));
    // The middle of the letters comes to the line, or their top.
    let line = |value: &str| {
        ink(&format!(
            r#"<text x="50" y="100" dominant-baseline="{value}">H</text>"#
        ))
    };
    let middle = line("central");
    assert!(
        middle.top < 98.0 && middle.bottom > 102.0,
        "central: {middle:?}"
    );
    let middle = line("middle");
    assert!(
        middle.top < 98.0 && middle.bottom > 102.0,
        "middle: {middle:?}"
    );
    let hanging = line("hanging");
    near("hanging", hanging.top, 100.0, 4.0);
    let before = line("text-before-edge");
    assert!(before.top > 99.5, "text-before-edge: {before:?}");
    let after = line("text-after-edge");
    assert!(after.bottom < 99.0, "text-after-edge: {after:?}");
    same_place("alphabetic", line("alphabetic"), base, (0.0, 0.0));
}

#[test]
fn on_a_path() {
    // 10.13. On a straight path the text is what it is on a line.
    let base = ink(r#"<text x="50" y="100">HHH</text>"#);
    let path = |data: &str, attributes: &str, text: &str| {
        format!(
            r##"<path id="p" d="{data}" fill="none"/><text><textPath xlink:href="#p" {attributes}>{text}</textPath></text>"##
        )
    };
    for (name, body, by) in [
        ("a straight path", path("M50 100H350", "", "HHH"), 0.0),
        ("in two parts", path("M50 100H100H350", "", "HHH"), 0.0),
        (
            "startOffset",
            path("M50 100H350", r#"startOffset="40""#, "HHH"),
            40.0,
        ),
        (
            "startOffset in per cent",
            path("M50 100H350", r#"startOffset="25%""#, "HHH"),
            75.0,
        ),
        (
            "href of SVG 2",
            path("M50 100H350", "", "HHH").replace("xlink:href", "href"),
            0.0,
        ),
        (
            "moved path",
            path("M0 0H300", "", "HHH").replace("<path", r#"<path transform="translate(50 100)""#),
            0.0,
        ),
        (
            "pathLength",
            path("M50 100H350", r#"startOffset="1""#, "HHH")
                .replace("<path", r#"<path pathLength="3""#),
            100.0,
        ),
        (
            "tspan inside",
            path("M50 100H350", "", "H<tspan>HH</tspan>"),
            0.0,
        ),
    ] {
        same_place(name, ink(&body), base, (by, 0.0));
    }
    let middle = ink(&path(
        "M50 100H350",
        r#"startOffset="50%" text-anchor="middle""#,
        "HHH",
    ));
    near(
        "in the middle",
        (middle.left + middle.right) / 2.0,
        200.0,
        1.0,
    );
    // Downwards: turned by a quarter, the tops to the right.
    let down = ink(&path("M100 20V180", "", "HHH"));
    near("down the page, left", down.left, 100.0, 0.7);
    near("down the page, top", down.top, 20.0 + base.left - 50.0, 0.8);
    near("down the page, length", down.height(), base.width(), 1.0);
    near(
        "down the page, height of the letters",
        down.width(),
        base.height(),
        0.7,
    );
    // What does not fit on the path is not drawn.
    let short = ink(&path("M50 100H75", "", "HHHHHHHH"));
    assert!(short.right <= 82.0, "past the end: {short:?}");
    for attributes in [r#"startOffset="500""#, r#"startOffset="-500""#] {
        assert!(
            ink_between(&path("M50 100H350", attributes, "HHH"), 0.0, 400.0).is_none(),
            "{attributes}"
        );
    }
    // A circle: every letter stands on it, none inside.
    let circle = "M200 40A60 60 0 1 1 199.9 40Z";
    let text = "HHHHHHHHHHHHHHHHHHHH";
    let image = render("circle", wide(&path(circle, "", text)).as_bytes(), SCALE);
    let far = |at: usize| {
        let (x, y) = (at as u32 % image.width, at as u32 / image.width);
        (f64::from(x) / 4.0 - 200.0).hypot(f64::from(y) / 4.0 - 100.0)
    };
    let radii: Vec<f64> = (0..image.pixels.len())
        .filter(|&at| image.pixels[at] >> 24 > 128)
        .map(far)
        .collect();
    let (low, high) = radii
        .iter()
        .fold((f64::MAX, 0.0), |(low, high), &r| (r.min(low), r.max(high)));
    assert!(
        low > 58.0 && high < 60.0 + base.height() + 3.0,
        "between {low} and {high}"
    );
    let round = ink(&path(circle, "", text));
    assert!(
        round.width() > 125.0 && round.height() > 125.0,
        "all the way round: {round:?}"
    );
    // SVG 2: other shapes, and the path of a missing or wrong element.
    let shape = r##"<rect id="p" x="50" y="100" width="300" height="50" fill="none"/><text><textPath href="#p">HHH</textPath></text>"##;
    same_place("on a rectangle", ink(shape), base, (0.0, 0.0));
    for body in [
        r##"<text><textPath href="#none">HHH</textPath></text>"##,
        "<text><textPath>HHH</textPath></text>",
    ] {
        assert!(ink_between(body, 0.0, 400.0).is_none(), "{body}");
    }
}

#[test]
fn directions() {
    // 10.7. From right to left the start of a line is its right end.
    let start = ink(r#"<text x="200" y="100">&#1488;&#1489;&#1490;</text>"#);
    assert!(
        start.left > 195.0,
        "Hebrew with the default direction: {start:?}"
    );
    let rtl = ink(r#"<text x="200" y="100" direction="rtl">&#1488;&#1489;&#1490;</text>"#);
    assert!(rtl.right < 205.0, "starts at the right: {rtl:?}");
    near("the same letters", rtl.width(), start.width(), 0.8);
    let end = ink(
        r#"<text x="200" y="100" direction="rtl" text-anchor="end">&#1488;&#1489;&#1490;</text>"#,
    );
    same_place("the end is at the left", end, start, (0.0, 0.0));
    // Hebrew runs to the left: gimel (narrow), then alef (wide) at the right.
    let alef = ink(r#"<text x="0" y="100">&#1488;</text>"#);
    let pair = ink(r#"<text x="50" y="100">&#1488;&#1493;</text>"#);
    let right = ink_between(
        r#"<text x="50" y="100">&#1488;&#1493;</text>"#,
        pair.right - alef.width() + 0.5,
        400.0,
    )
    .unwrap();
    near(
        "the first letter is the last to the left",
        right.area,
        alef.area,
        alef.area * 0.25,
    );
    // Overridden, Latin letters run backwards: an l and an H.
    let forward = r#"<text x="50" y="100">lH</text>"#;
    let backward = r#"<text x="50" y="100" direction="rtl" unicode-bidi="bidi-override" text-anchor="end">lH</text>"#;
    let half = |body: &str| {
        let whole = ink(body);
        ink_between(body, 0.0, (whole.left + whole.right) / 2.0)
            .unwrap()
            .area
            / whole.area
    };
    let (forward, backward) = (half(forward), half(backward));
    assert!(
        forward > backward + 0.1,
        "the l is at the right: {forward}, {backward}"
    );
}

#[test]
fn down_the_page() {
    // 10.7.2: columns, Latin letters lying on their side, others upright.
    for mode in [
        r#"writing-mode="tb""#,
        r#"writing-mode="vertical-rl""#,
        r#"style="writing-mode:vertical-lr""#,
        r#"writing-mode="tb-rl""#,
    ] {
        let across = ink(r#"<text x="200" y="50">HHH</text>"#);
        let down = ink(&format!(r#"<text x="200" y="50" {mode}>HHH</text>"#));
        near(
            &format!("{mode}, length"),
            down.height(),
            across.width(),
            1.0,
        );
        near(
            &format!("{mode}, width"),
            down.width(),
            across.height(),
            1.0,
        );
        assert!(down.top >= 49.5 && down.top < 56.0, "{mode}: {down:?}");
        assert!(
            down.left < 200.0 && down.right > 200.0,
            "{mode}: centred on the line: {down:?}"
        );
    }
    let across = ink(r#"<text x="200" y="50" writing-mode="lr-tb">HHH</text>"#);
    same_place(
        "lr-tb",
        across,
        ink(r#"<text x="200" y="50">HHH</text>"#),
        (0.0, 0.0),
    );
    // CSS Writing Modes 3: text-orientation: upright stands Latin upright in a
    // vertical column; sideways rotates as in mixed.
    let upright = ink(
        r#"<text x="200" y="50" writing-mode="vertical-rl" text-orientation="upright">HHH</text>"#,
    );
    let sideways = ink(
        r#"<text x="200" y="50" writing-mode="vertical-rl" text-orientation="sideways">HHH</text>"#,
    );
    assert!(upright.height() > upright.width(), "upright: {upright:?}");
    near("sideways length", sideways.height(), across.width(), 1.0);
    // CJK characters stay upright in mixed mode too.
    if let Some(cjk) = ink_between(
        r#"<text x="200" y="50" writing-mode="vertical-rl">一二三</text>"#,
        0.0,
        400.0,
    ) {
        assert!(cjk.height() > cjk.width(), "cjk vertical: {cjk:?}");
    }
}

#[test]
fn paint_of_text() {
    // Fill, stroke, gradients, patterns, opacity, clip and mask as for shapes.
    let base = ink(r#"<text x="50" y="100">HHH</text>"#);
    let outlined = ink(r#"<text x="50" y="100" stroke="black" stroke-width="2">HHH</text>"#);
    near("stroke", outlined.width(), base.width() + 2.0, 0.7);
    near("stroke", outlined.height(), base.height() + 2.0, 0.7);
    assert!(ink_between(r#"<text x="50" y="100" fill="none">HHH</text>"#, 0.0, 400.0).is_none());
    assert!(
        ink_between(
            r#"<text x="50" y="100" visibility="hidden">HHH</text>"#,
            0.0,
            400.0
        )
        .is_none()
    );
    assert!(
        ink_between(
            r#"<text x="50" y="100" font-size="0">HHH</text>"#,
            0.0,
            400.0
        )
        .is_none()
    );
    let hidden = ink(
        r#"<text x="50" y="100" visibility="hidden">H<tspan visibility="visible">H</tspan>H</text>"#,
    );
    assert!(
        hidden.left > base.left + 5.0 && hidden.right < base.right - 5.0,
        "keeps its place: {hidden:?}"
    );
    let colors = |body: &str| {
        let image = render(body, wide(body).as_bytes(), SCALE);
        let mut found: Vec<u32> = image
            .pixels
            .iter()
            .copied()
            .filter(|pixel| pixel >> 24 == 255)
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    };
    assert_eq!(
        colors(r#"<text x="50" y="100" fill="red">HHH</text>"#),
        [0xffff_0000]
    );
    assert_eq!(
        colors(r##"<text x="50" y="100" fill="red" style="fill:#00f">HHH</text>"##),
        [0xff00_00ff]
    );
    let two = colors(r#"<text x="50" y="100" fill="red">H<tspan fill="blue">H</tspan></text>"#);
    assert_eq!(two, [0xff00_00ff, 0xffff_0000]);
    // The box of the whole text: from red at its left to blue at its right.
    let body = r#"<linearGradient id="g"><stop offset="0.5" stop-color="red"/><stop offset="0.5" stop-color="blue"/></linearGradient><text x="50" y="100" fill="url(#g)">HH<tspan>HH</tspan></text>"#;
    assert_eq!(colors(body), [0xff00_00ff, 0xffff_0000]);
    let whole = ink(body);
    let image = render(body, wide(body).as_bytes(), SCALE);
    let last_red = image
        .pixels
        .iter()
        .enumerate()
        .filter(|(_, pixel)| **pixel == 0xffff_0000)
        .map(|(at, _)| f64::from(at as u32 % image.width) / 4.0)
        .fold(0.0, f64::max);
    near(
        "the middle of the box",
        last_red,
        (whole.left + whole.right) / 2.0,
        6.0,
    );
    // Letters as a clip: only there does the red show.
    let clip = r#"<clipPath id="c"><text x="50" y="100">HHH</text></clipPath><rect width="400" height="200" fill="red" clip-path="url(#c)"/>"#;
    same_place("as a clip", ink(clip), base, (0.0, 0.0));
    let mask = r#"<mask id="m" maskUnits="userSpaceOnUse" width="400" height="200"><text x="50" y="100" fill="white">HHH</text></mask><rect width="400" height="200" fill="red" mask="url(#m)"/>"#;
    same_place("as a mask", ink(mask), base, (0.0, 0.0));
    let filter = r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="400" height="200"><feOffset dx="60" dy="-30"/></filter><text x="50" y="100" filter="url(#f)">HHH</text>"#;
    same_place("filtered", ink(filter), base, (60.0, -30.0));
}

#[test]
fn other_scripts() {
    // Characters of several fonts, combining marks, beyond the first plane,
    // and one that no font has: something is drawn, in the line's height.
    for text in [
        "Ж",
        "Ω",
        "é",
        "e\u{301}",
        "\u{1d49c}",
        "漢字",
        "ﬁ",
        "\u{e000}",
        "👍",
        "ab\u{200d}cd",
        "\u{202e}ab",
        "العربية",
    ] {
        let body = format!(r#"<text x="50" y="100">{text} H</text>"#);
        let drawn = ink(&body);
        assert!(
            drawn.top > 65.0 && drawn.bottom < 125.0,
            "{text}: {drawn:?}"
        );
    }
    let mark = ink("<text x=\"50\" y=\"100\">e\u{301}</text>");
    let letter = ink(r#"<text x="50" y="100">e</text>"#);
    assert!(
        mark.top < letter.top - 1.0,
        "the accent lies over the letter: {mark:?}, {letter:?}"
    );
    near("the accent takes no width", mark.right, letter.right, 2.0);
    // Kerning, where the font has it, moves together and never apart.
    let kerned = ink(r#"<text x="50" y="100" font-size="60">AVAVAV</text>"#);
    let apart =
        ink(r#"<text x="50" y="100" font-size="60" style="font-kerning:none">AVAVAV</text>"#);
    assert!(
        kerned.width() <= apart.width() + 0.5,
        "{kerned:?}, {apart:?}"
    );
}

#[test]
fn broken_text() {
    for body in [
        "<text x=\"a\" y=\"\">H</text>",
        r#"<text x="1e30" y="-1e30">H</text>"#,
        r#"<text font-size="1e9">H</text>"#,
        r#"<text font-size="-5">H</text>"#,
        r#"<text rotate="x">H</text>"#,
        r#"<text textLength="-1">H</text>"#,
        r#"<text textLength="1e30" lengthAdjust="spacingAndGlyphs">HH</text>"#,
        r#"<text letter-spacing="1e30">HH</text>"#,
        r#"<text letter-spacing="-1e30">HH</text>"#,
        "<tspan>H</tspan>",
        "<textPath>H</textPath>",
        r##"<text id="t"><tref xlink:href="#t"/></text>"##,
        r##"<text id="t"><textPath href="#t">H</textPath></text>"##,
        r##"<path id="p" d="M0 0"/><text><textPath href="#p">HH</textPath></text>"##,
        r##"<path id="p" d="M0 0L1e30 0"/><text><textPath href="#p" startOffset="1e29">HH</textPath></text>"##,
        r#"<text x="0 0 0 0 0 0 0 0 0"></text>"#,
        r#"<text font-family="">H</text>"#,
        r#"<text font-family="',;">H</text>"#,
        r#"<text style="font:x">H</text>"#,
        r#"<text baseline-shift="1e30">H</text>"#,
    ] {
        survives(body, wide(body).as_bytes());
    }
    // Long text takes no more than its share of time.
    let long = format!("<text>{}</text>", "H ".repeat(20_000));
    let start = std::time::Instant::now();
    survives("long", wide(&long).as_bytes());
    let deep = format!(
        "<text>{}H{}</text>",
        "<tspan dx=\"1\">".repeat(300),
        "</tspan>".repeat(300)
    );
    survives("deep", wide(&deep).as_bytes());
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}
