//! More of SVG: boxes of elements, reuse with sizes, transforms by CSS, clip
//! shapes, inheritance, colours, embedded data, and documents at their limits.
//! Section numbers without a mark are those of SVG 1.1.

use crate::svg::*;

/// Shows only the left half of the element's box: where it ends, the box's
/// middle is. `body` must have `clip-path="url(#h)"` where it belongs.
fn halved(body: &str) -> String {
    format!(
        r#"<clipPath id="h" clipPathUnits="objectBoundingBox"><rect x="-1" y="-1" width="1.5" height="3"/></clipPath>{body}"#
    )
}

#[test]
fn boxes() {
    let mut cases = Cases::default();
    // Section 7.11 and SVG 2 section 8.10: the tight box of the geometry alone,
    // without strokes, clips, masks, filters or what is not rendered.
    for (name, body, probes) in [
        (
            "box of a rect",
            r#"<rect x="20" y="20" width="60" height="60" fill="red" clip-path="url(#h)"/>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box without the stroke",
            r#"<rect x="20" y="20" width="40" height="40" fill="red" stroke="red" stroke-width="20" clip-path="url(#h)"/>"#,
            "37,40 #ff0000; 43,40 none; 12,40 #ff0000",
        ),
        (
            "box of a circle",
            r#"<circle cx="50" cy="50" r="40" fill="red" clip-path="url(#h)"/>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of an ellipse",
            r#"<ellipse cx="40" cy="50" rx="20" ry="10" fill="red" clip-path="url(#h)"/>"#,
            "37,50 #ff0000; 43,50 none",
        ),
        (
            "box of a line",
            r#"<line x1="20" y1="20" x2="60" y2="60" stroke="red" stroke-width="10" clip-path="url(#h)"/>"#,
            "35,35 #ff0000; 45,45 none",
        ),
        (
            "box of a polygon",
            r#"<polygon points="20,20 80,50 20,80" fill="red" clip-path="url(#h)"/>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        // Tight: to 0.75 of the way to the control points, 10 to 70.
        (
            "box of a cubic curve",
            r#"<path d="M10 20C90 20 90 80 10 80" fill="red" clip-path="url(#h)"/>"#,
            "37,50 #ff0000; 43,50 none",
        ),
        // Half of the way: 10 to 50.
        (
            "box of a quadratic curve",
            r#"<path d="M10 20Q90 50 10 80" fill="red" clip-path="url(#h)"/>"#,
            "27,50 #ff0000; 33,50 none",
        ),
        (
            "box of an arc",
            r#"<path d="M50 20A30 30 0 0 1 50 80Z" fill="red" clip-path="url(#h)"/>"#,
            "62,50 #ff0000; 68,50 none",
        ),
        (
            "box of two subpaths",
            r#"<path d="M10 10h10v10h-10zM80 80h10v10h-10z" fill="red" clip-path="url(#h)"/>"#,
            "15,15 #ff0000; 85,85 none",
        ),
        (
            "box of a group",
            r#"<g fill="red" clip-path="url(#h)"><rect x="10" y="10" width="20" height="80"/><rect x="30" y="10" width="60" height="80"/></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of a group with transforms",
            r#"<g fill="red" clip-path="url(#h)"><rect width="10" height="80" transform="translate(10 10)"/><g transform="scale(2)"><rect x="10" y="5" width="35" height="40"/></g></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of a turned shape",
            r#"<g fill="red" clip-path="url(#h)"><rect width="40" height="40" transform="translate(50 10) rotate(45)"/></g>"#,
            "47,40 #ff0000; 53,40 none",
        ),
        (
            "box in turned units",
            r#"<g transform="translate(90 10) rotate(90)"><rect width="80" height="80" fill="red" clip-path="url(#h)"/></g>"#,
            "50,47 #ff0000; 50,53 none",
        ),
        (
            "box of a group in a group",
            r#"<g clip-path="url(#h)"><g><g/><circle cx="20" cy="50" r="10" fill="red"/></g><g><rect x="70" y="40" width="20" height="20" fill="blue"/></g></g>"#,
            "20,50 #ff0000; 80,50 none",
        ),
        (
            "box of what is not rendered",
            r#"<g fill="red" clip-path="url(#h)"><rect x="20" y="20" width="60" height="60"/><rect x="80" width="1000" height="10" display="none"/><defs><rect width="5000" height="5"/></defs></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of what is hidden",
            r#"<g fill="red" clip-path="url(#h)"><rect x="10" y="20" width="40" height="60"/><rect x="50" y="20" width="40" height="60" visibility="hidden"/></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        // SVG 2: "clipping, masking, filter effects ... do not affect" it.
        (
            "box of clipped content",
            r#"<clipPath id="k"><rect width="60" height="100"/></clipPath><g clip-path="url(#h)"><rect x="10" y="20" width="80" height="60" fill="red" clip-path="url(#k)"/></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of a use",
            r##"<defs><rect id="r" width="30" height="80" fill="red"/></defs><g clip-path="url(#h)"><use href="#r" x="20" y="10"/><use href="#r" x="50" y="10"/></g>"##,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of one use",
            r##"<defs><rect id="r" x="10" width="60" height="80" fill="red"/></defs><use href="#r" x="10" y="10" clip-path="url(#h)"/>"##,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of an inner svg",
            r#"<g clip-path="url(#h)"><svg x="20" y="20" width="60" height="60" viewBox="0 0 6 6"><rect width="6" height="6" fill="red"/></svg></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of a switch",
            r#"<switch clip-path="url(#h)"><rect width="5" height="5" requiredExtensions="x"/><rect x="20" y="20" width="60" height="60" fill="red"/></switch>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "box of a link",
            r##"<a href="#" clip-path="url(#h)"><rect x="20" y="20" width="60" height="60" fill="red"/></a>"##,
            "47,50 #ff0000; 53,50 none",
        ),
        // An empty group has no box, and nothing to show.
        (
            "box of nothing",
            r#"<g clip-path="url(#h)"/><rect y="90" width="100" height="10" fill="blue"/>"#,
            "50,50 none; 50,95 #0000ff",
        ),
    ] {
        cases.draw(name, &halved(body), probes);
    }
    // The box of a picture is its place.
    let png = format!("data:image/png;base64,{}", base64(&small_png()));
    let image = format!(
        r#"<g clip-path="url(#h)"><image x="20" y="20" width="60" height="60" href="{png}"/></g>"#
    );
    cases.draw(
        "box of a picture",
        &halved(&image),
        "47,30 #ff0000; 47,70 #00ff00; 53,30 none",
    );
    // Groups as the reference of masks, gradients and filters.
    draw_all(&[
        (
            "mask in the box of a group",
            r#"<mask id="m" x="0" y="0" width="0.5" height="1"><rect width="100" height="100" fill="white"/></mask><g mask="url(#m)" fill="red"><rect x="20" y="20" width="30" height="60"/><rect x="50" y="20" width="30" height="60"/></g>"#,
            "47,50 #ff0000; 53,50 none",
        ),
        (
            "filter in the box of a group",
            r#"<filter id="f" x="0" y="0" width="0.5" height="1"><feFlood flood-color="blue"/></filter><g filter="url(#f)" stroke="red" stroke-width="10"><rect x="20" y="20" width="30" height="60"/><circle cx="70" cy="50" r="10"/></g>"#,
            "47,50 #0000ff; 53,50 none; 17,50 none",
        ),
        // Paint on a group is inherited, and each child has its own box.
        (
            "gradient on a group",
            r#"<linearGradient id="g"><stop offset="0.5" stop-color="red"/><stop offset="0.5" stop-color="blue"/></linearGradient><g fill="url(#g)"><rect width="40" height="100"/><rect x="60" width="40" height="100"/></g>"#,
            "17,50 #ff0000; 23,50 #0000ff; 77,50 #ff0000; 83,50 #0000ff",
        ),
    ]);
}

#[test]
fn reuse_of_viewports() {
    let mut cases = Cases::default();
    // Section 5.6: a 'symbol' becomes an 'svg' of the size given by 'use', or
    // all of the viewport; an 'svg' takes over the size where one is given.
    let symbol = r#"<defs><symbol id="s" viewBox="0 0 10 10"><rect x="-10" width="30" height="10" fill="blue"/><rect width="10" height="10" fill="red"/></symbol>
        <svg id="v" width="50" height="50" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg></defs>"#;
    for (name, body, probes) in [
        (
            "symbol",
            r##"<use href="#s"/>"##,
            "3,3 #ff0000; 97,97 #ff0000",
        ),
        (
            "symbol of a size",
            r##"<use href="#s" x="20" y="30" width="40" height="40"/>"##,
            "22,32 #ff0000; 57,67 #ff0000; 17,50 none; 63,50 none",
        ),
        (
            "symbol of another shape",
            r##"<use href="#s" x="0" y="0" width="100" height="50"/>"##,
            "28,25 #ff0000; 72,25 #ff0000; 20,25 #0000ff; 80,25 #0000ff; 50,55 none",
        ),
        (
            "symbol in per cent",
            r##"<use href="#s" width="50%" height="50%"/>"##,
            "3,3 #ff0000; 47,47 #ff0000; 53,30 none",
        ),
        (
            "symbol of no size",
            r##"<use href="#s" width="0" height="10"/>"##,
            "3,3 none; 50,50 none",
        ),
        (
            "svg used as it is",
            r##"<use href="#v" x="10"/>"##,
            "12,2 #ff0000; 57,47 #ff0000; 63,20 none",
        ),
        (
            "svg used at a size",
            r##"<use href="#v" x="10" width="80" height="80"/>"##,
            "12,2 #ff0000; 87,77 #ff0000; 93,20 none",
        ),
        (
            "svg used at a width",
            r##"<use href="#v" width="80"/>"##,
            "13,25 none; 17,3 #ff0000; 62,47 #ff0000; 67,25 none",
        ),
        (
            "size without meaning",
            r##"<defs><rect id="r" width="20" height="20" fill="red"/></defs><use href="#r" width="90" height="90"/>"##,
            "17,17 #ff0000; 23,23 none",
        ),
        (
            "group used",
            r##"<defs><g id="g" fill="red"><rect width="20" height="20"/><rect x="40" width="20" height="20" fill="blue"/></g></defs><use href="#g" y="50"/>"##,
            "10,60 #ff0000; 50,60 #0000ff; 10,10 none",
        ),
    ] {
        cases.draw(&format!("use {name}"), &format!("{symbol}{body}"), probes);
    }
    draw_all(&[
        // SVG 2: 'overflow' of the symbol, 'refX', and its own size.
        (
            "symbol visible",
            r##"<symbol id="s" viewBox="0 0 10 10" overflow="visible"><rect x="-5" width="10" height="10" fill="red"/></symbol><use href="#s" x="30" y="30" width="40" height="40"/>"##,
            "12,50 #ff0000; 48,50 #ff0000; 53,50 none",
        ),
        (
            "symbol stretched",
            r##"<symbol id="s" viewBox="0 0 10 10" preserveAspectRatio="none"><rect width="10" height="10" fill="red"/></symbol><use href="#s" width="100" height="40"/>"##,
            "3,3 #ff0000; 97,37 #ff0000; 50,43 none",
        ),
        // Rules see the element where it stands, styles follow the copy.
        (
            "use and rules",
            r##"<style>.a rect{fill:red} .b rect{fill:blue}</style><g class="a"><rect id="r" width="20" height="20"/></g><g class="b"><use href="#r" x="50"/></g>"##,
            "10,10 #ff0000; 60,10 #ff0000",
        ),
        (
            "use of an outside file",
            r##"<use href="other.svg#x"/><use href="#"/><use/><rect y="50" width="100" height="50" fill="red"/>"##,
            "50,25 none; 50,75 #ff0000",
        ),
        // Things that cannot be used, or not from there.
        (
            "use of a clip path",
            r##"<clipPath id="c"><rect width="100" height="100"/></clipPath><use href="#c" fill="red"/><rect y="90" width="100" height="10" fill="blue"/>"##,
            "50,50 none; 50,95 #0000ff",
        ),
    ]);
}

#[test]
fn transforms_of_css() {
    let mut cases = Cases::default();
    // CSS Transforms 1, through the 'style' attribute and rules. For SVG
    // elements the origin is that of the user space, not the box's middle.
    let bar = |style: &str| format!(r#"<rect width="40" height="10" fill="red" style="{style}"/>"#);
    for (style, probes) in [
        (
            "transform:translate(20px,30px)",
            "22,32 #ff0000; 57,37 #ff0000; 17,35 none",
        ),
        (
            "transform:translate(20px)",
            "22,5 #ff0000; 57,5 #ff0000; 17,5 none",
        ),
        (
            "transform:translateX(20px)",
            "22,5 #ff0000; 57,5 #ff0000; 17,5 none",
        ),
        (
            "transform:translateY(30px)",
            "2,32 #ff0000; 37,37 #ff0000; 20,27 none",
        ),
        ("transform:scale(2)", "77,17 #ff0000; 83,10 none"),
        ("transform:scaleX(2)", "77,7 #ff0000; 40,13 none"),
        ("transform:scaleY(2)", "37,17 #ff0000; 43,10 none"),
        (
            "transform:translate(50px,50px) rotate(90deg)",
            "45,70 #ff0000; 42,87 #ff0000; 55,70 none",
        ),
        (
            "transform:translate(50px,50px) rotate(0.25turn)",
            "45,70 #ff0000; 55,70 none",
        ),
        (
            "transform:translate(50px,50px) rotate(100grad)",
            "45,70 #ff0000; 55,70 none",
        ),
        (
            "transform:translate(50px,50px) rotate(1.5708rad)",
            "45,70 #ff0000; 55,70 none",
        ),
        ("transform:skewX(45deg)", "44,8 #ff0000; 2,8 none"),
        ("transform:skewY(45deg)", "20,25 #ff0000; 20,15 none"),
        ("transform:skew(45deg)", "44,8 #ff0000; 2,8 none"),
        ("transform:skew(0deg,45deg)", "20,25 #ff0000; 20,15 none"),
        (
            "transform:matrix(1,0,0,1,20,30)",
            "22,32 #ff0000; 57,37 #ff0000",
        ),
        ("transform:none", "2,2 #ff0000; 37,7 #ff0000; 43,5 none"),
        // Percentages are of the reference box: the viewport.
        (
            "transform:translate(20%,30%)",
            "22,32 #ff0000; 57,37 #ff0000; 17,35 none",
        ),
        // The box as the reference, and other origins.
        (
            "transform-box:fill-box;transform:translate(50%,100%)",
            "22,12 #ff0000; 57,17 #ff0000; 17,15 none",
        ),
        (
            "transform-box:fill-box;transform-origin:50% 50%;transform:rotate(180deg)",
            "2,2 #ff0000; 37,7 #ff0000",
        ),
        (
            "transform-box:fill-box;transform-origin:center;transform:rotate(90deg)",
            "17,2 #ff0000; 22,22 #ff0000; 12,5 none; 28,5 none",
        ),
        (
            "transform-origin:20px 5px;transform:rotate(90deg)",
            "17,2 #ff0000; 22,22 #ff0000; 12,5 none; 28,5 none",
        ),
        (
            "transform-origin:50px 50px;transform:rotate(90deg)",
            "92,2 #ff0000; 97,37 #ff0000; 87,20 none",
        ),
        // By keywords, of the viewport.
        (
            "transform-origin:center;transform:rotate(180deg)",
            "97,97 #ff0000; 62,92 #ff0000; 57,95 none; 5,5 none",
        ),
        (
            "transform-origin:50% 0;transform:scaleX(-1)",
            "97,5 #ff0000; 62,5 #ff0000; 57,5 none; 5,5 none",
        ),
        (
            "transform-origin:left 50px;transform:scaleY(-1)",
            "5,97 #ff0000; 37,92 #ff0000; 5,87 none; 5,5 none",
        ),
    ] {
        cases.draw(&format!("css {style}"), &bar(style), probes);
    }
    draw_all(&[
        // The property beats the attribute, and so does a rule.
        (
            "css transform wins",
            r#"<style>rect{transform:translate(50px,50px)}</style><rect width="20" height="20" fill="red" transform="translate(0,70)"/>"#,
            "60,60 #ff0000; 10,80 none",
        ),
        (
            "transform-origin attribute",
            r#"<rect width="40" height="10" fill="red" transform="rotate(90)" transform-origin="20 5"/>"#,
            "17,2 #ff0000; 22,22 #ff0000; 12,5 none; 28,5 none",
        ),
        (
            "transform-origin on a group",
            r#"<g transform-origin="50 50" transform="scale(2)"><rect x="40" y="40" width="20" height="20" fill="red"/></g>"#,
            "32,32 #ff0000; 67,67 #ff0000; 27,50 none; 73,50 none",
        ),
        // Errors in the attribute: SVG 2 and CSS drop the whole of it.
        (
            "transform unknown",
            r#"<rect width="20" height="20" fill="red" transform="translate(50) nonsense(3)"/>"#,
            "10,10 #ff0000; 60,10 none",
        ),
        (
            "transform of too few numbers",
            r#"<rect width="20" height="20" fill="red" transform="matrix(1 0 0)"/>"#,
            "10,10 #ff0000",
        ),
        (
            "transform of too many numbers",
            r#"<rect width="20" height="20" fill="red" transform="translate(50 0 0 0)"/>"#,
            "10,10 #ff0000; 60,10 none",
        ),
        (
            "rotate about half a point",
            r#"<rect width="20" height="20" fill="red" transform="rotate(90 50)"/>"#,
            "10,10 #ff0000",
        ),
    ]);
    for bad in [
        "rotate()",
        "rotate(",
        "rotate(1e999)",
        "scale(1e30) scale(1e30)",
        "translate(NaN)",
        "matrix(1e38 1e38 1e38 1e38 0 0)",
        "scale(1e-30)",
        ",,,",
        "translate 5",
    ] {
        survives(
            bad,
            wrapped(&format!(
                r#"<rect width="20" height="20" transform="{bad}"/>"#
            ))
            .as_bytes(),
        );
    }
}

#[test]
fn clips_of_every_kind() {
    let mut cases = Cases::default();
    let red = r#"<rect width="100" height="100" fill="red" clip-path="url(#c)"/>"#;
    let inside = "50,50 #ff0000; 23,23 #ff0000; 77,77 #ff0000; 17,50 none; 83,50 none; 50,17 none; 50,83 none";
    for (name, clip, probes) in [
        (
            "path",
            r#"<clipPath id="c"><path d="M20 20H80V80H20z"/></clipPath>"#,
            inside,
        ),
        (
            "polygon",
            r#"<clipPath id="c"><polygon points="20,20 80,20 80,80 20,80"/></clipPath>"#,
            inside,
        ),
        (
            "turned path",
            r#"<clipPath id="c"><path d="M-30 -30H30V30H-30z" transform="translate(50 50) rotate(90)"/></clipPath>"#,
            inside,
        ),
        (
            "circle",
            r#"<clipPath id="c"><circle cx="50" cy="50" r="30"/></clipPath>"#,
            "50,50 #ff0000; 23,50 #ff0000; 24,24 none; 50,17 none",
        ),
        (
            "rounded",
            r#"<clipPath id="c"><rect x="20" y="20" width="60" height="60" rx="20"/></clipPath>"#,
            "50,50 #ff0000; 22,50 #ff0000; 22,22 none; 78,78 none",
        ),
        // A child may be clipped by another path.
        (
            "child with a clip",
            r#"<clipPath id="a"><rect width="80" height="80"/></clipPath><clipPath id="c"><rect x="20" y="20" width="80" height="80" clip-path="url(#a)"/></clipPath>"#,
            inside,
        ),
        (
            "two children, one with a clip",
            r#"<clipPath id="a"><rect width="10" height="100"/></clipPath><clipPath id="c"><rect width="50" height="100" clip-path="url(#a)"/><rect x="90" width="10" height="100"/></clipPath>"#,
            "5,50 #ff0000; 15,50 none; 95,50 #ff0000; 85,50 none",
        ),
        // "clip-path" on 'use', and on what it uses.
        (
            "use with a clip",
            r##"<defs><rect id="r" width="80" height="80"/></defs><clipPath id="a"><rect x="20" y="20" width="80" height="80"/></clipPath><clipPath id="c"><use href="#r" clip-path="url(#a)"/></clipPath>"##,
            inside,
        ),
        (
            "moved use",
            r##"<defs><rect id="r" width="60" height="60"/></defs><clipPath id="c"><use href="#r" x="20" y="10" transform="translate(0 10)"/></clipPath>"##,
            inside,
        ),
        // Only shapes, text and 'use' of them may be children.
        (
            "group inside",
            r#"<clipPath id="c"><g><rect width="100" height="100"/></g><rect x="20" y="20" width="60" height="60"/></clipPath>"#,
            inside,
        ),
        (
            "chain of clips",
            r#"<clipPath id="a"><rect x="20" width="80" height="100"/></clipPath><clipPath id="b" clip-path="url(#a)"><rect width="80" height="100"/></clipPath><clipPath id="c" clip-path="url(#b)"><rect y="20" width="100" height="60"/></clipPath>"#,
            inside,
        ),
        // Holes by a mixture of rules.
        (
            "rules mixed",
            r#"<clipPath id="c" clip-rule="evenodd"><path d="M20 20H80V80H20zM30 30H70V70H30z"/><rect x="40" y="40" width="20" height="20"/></clipPath>"#,
            "25,50 #ff0000; 35,50 none; 50,50 #ff0000",
        ),
        (
            "rule nonzero",
            r#"<clipPath id="c" clip-rule="evenodd"><path clip-rule="nonzero" d="M20 20H80V80H20zM30 30H70V70H30z"/></clipPath>"#,
            "25,50 #ff0000; 50,50 #ff0000",
        ),
        (
            "only hidden children",
            r#"<clipPath id="c"><rect width="100" height="100" visibility="hidden"/></clipPath>"#,
            "50,50 none",
        ),
        (
            "hidden and shown",
            r#"<clipPath id="c" visibility="hidden"><rect x="20" y="20" width="60" height="60" visibility="visible"/></clipPath>"#,
            inside,
        ),
    ] {
        cases.draw(&format!("clip {name}"), &format!("{clip}{red}"), probes);
    }
    draw_all(&[
        (
            "clip none",
            r#"<rect width="50" height="50" fill="red" clip-path="none"/>"#,
            "25,25 #ff0000",
        ),
        // Two that overlap at half covered pixels stay one shape.
        (
            "clip of neighbours",
            r#"<clipPath id="c"><rect width="50.5" height="100"/><rect x="50.5" width="50" height="100"/></clipPath><rect width="100" height="100" fill="red" clip-path="url(#c)"/>"#,
            "48,50 #ff0000; 53,50 #ff0000",
        ),
        (
            "clip nested in groups",
            r#"<clipPath id="a"><circle cx="50" cy="50" r="40"/></clipPath><clipPath id="b"><rect y="50" width="100" height="50"/></clipPath><g clip-path="url(#a)"><g clip-path="url(#b)"><rect width="100" height="100" fill="red"/></g></g>"#,
            "50,75 #ff0000; 50,40 none; 15,85 none; 50,95 none",
        ),
        (
            "clip on a turned group",
            r#"<clipPath id="a"><rect width="40" height="20"/></clipPath><g transform="translate(50 10) rotate(45)" clip-path="url(#a)"><rect x="-100" y="-100" width="300" height="300" fill="red"/></g>"#,
            "57,32 #ff0000; 75,50 none; 50,5 none; 40,35 none",
        ),
        (
            "opacity in a clip of a turned group",
            r#"<clipPath id="a"><rect width="40" height="20"/></clipPath><g transform="translate(50 10) rotate(45)" clip-path="url(#a)" opacity="0.5"><rect x="-100" y="-100" width="300" height="300" fill="red"/><circle r="200" fill="blue"/></g>"#,
            "57,32 #0000ff80; 75,50 none; 50,5 none; 40,35 none",
        ),
    ]);
    // Clip paths in a circle are in error: anything but a hang.
    survives("clip circle", wrapped(&format!(r#"<clipPath id="c" clip-path="url(#d)"><rect width="9" height="9" clip-path="url(#c)"/></clipPath><clipPath id="d" clip-path="url(#c)"><rect width="9" height="9"/></clipPath>{red}"#)).as_bytes());
}

#[test]
fn inheritance() {
    // CSS 2.1 section 6.2: 'inherit' takes the parent's value
    // of any property. ('initial' and 'unset' came with CSS Cascade 3 and 4,
    // which SVG 2 lists but asks for nowhere; not tested.)
    draw_all(&[
        (
            "inherit opacity",
            r#"<g opacity="0.5"><rect width="100" height="100" fill="red" opacity="inherit"/></g>"#,
            "50,50 #ff000040",
        ),
        (
            "inherit a clip",
            r#"<clipPath id="c"><rect width="50" height="100"/></clipPath><g clip-path="url(#c)"><rect x="0" width="100" height="100" fill="red" clip-path="inherit"/></g>"#,
            "25,50 #ff0000; 75,50 none",
        ),
        (
            "inherit display",
            r#"<g display="inline"><rect width="100" height="100" fill="red" display="inherit"/></g>"#,
            "50,50 #ff0000",
        ),
        (
            "inherit fill in a style",
            r#"<g fill="red"><rect width="100" height="100" fill="blue" style="fill:inherit"/></g>"#,
            "50,50 #ff0000",
        ),
        (
            "inherit stops",
            r#"<linearGradient id="g" stop-color="red" stop-opacity="0.5"><stop stop-color="inherit" stop-opacity="inherit"/></linearGradient><rect width="100" height="100" fill="url(#g)"/>"#,
            "50,50 #ff000080",
        ),
        (
            "inherit a flood",
            r#"<filter id="f" x="0" y="0" width="1" height="1" flood-color="lime" color-interpolation-filters="sRGB"><feFlood flood-color="inherit"/></filter><rect width="100" height="100" filter="url(#f)"/>"#,
            "50,50 #00ff00",
        ),
        // 'stop-color' and the others do not inherit by themselves.
        (
            "stops do not inherit",
            r#"<linearGradient id="g" stop-color="red"><stop/></linearGradient><rect width="100" height="100" fill="url(#g)"/>"#,
            "50,50 #000000",
        ),
        (
            "everything of a stroke",
            r#"<g fill="none" stroke="red" stroke-width="20" stroke-linecap="square" stroke-dasharray="10 1000" stroke-dashoffset="-20" stroke-opacity="0.5"><path d="M10 50H90"/></g>"#,
            "25,50 #ff000080; 45,50 #ff000080; 53,50 none; 17,50 none",
        ),
        (
            "joins inherit",
            r#"<g fill="none" stroke="red" stroke-width="20" stroke-linejoin="round"><path d="M20 80V30H80"/></g>"#,
            "12,22 none; 15,25 #ff0000; 30,22 #ff0000",
        ),
        (
            "rules inherit",
            r#"<g fill-rule="evenodd" fill="red"><path d="M10 10H90V90H10zM30 30H70V70H30z"/></g>"#,
            "20,50 #ff0000; 50,50 none",
        ),
        (
            "currentColor passes on as a colour",
            // 'color' of the element where the value is used.
            r#"<g color="red" fill="currentColor"><rect width="50" height="100"/><rect x="50" width="50" height="100" color="blue"/></g>"#,
            "25,50 #ff0000; 75,50 #0000ff",
        ),
        (
            "color inherit",
            r#"<g color="red"><rect width="100" height="100" color="inherit" fill="currentColor"/></g>"#,
            "50,50 #ff0000",
        ),
    ]);
}

#[test]
fn colors_of_css() {
    let mut cases = Cases::default();
    for (value, color) in [
        // CSS Color 4 notations that files of today have.
        ("#f008", "#ff000088"),
        ("#ff000080", "#ff000080"),
        ("rgb(255 0 0)", "#ff0000"),
        ("rgb(255 0 0 / 50%)", "#ff000080"),
        ("rgb(255 0 0 / 0.5)", "#ff000080"),
        ("rgba(100%, 0%, 0%, 0.5)", "#ff000080"),
        ("rgba(255, 0, 0, 50%)", "#ff000080"),
        ("RGB(255,0,0)", "#ff0000"),
        ("hsl(0, 100%, 50%)", "#ff0000"),
        ("hsl(60, 100%, 50%)", "#ffff00"),
        ("hsl(180, 100%, 50%)", "#00ffff"),
        ("hsl(300, 100%, 50%)", "#ff00ff"),
        ("hsl(-120, 100%, 50%)", "#0000ff"),
        ("hsl(480, 100%, 50%)", "#00ff00"),
        ("hsl(120deg 100% 50%)", "#00ff00"),
        ("hsl(0.5turn 100% 50%)", "#00ffff"),
        ("hsl(30, 50%, 40%)", "#996633"),
        ("hsl(0, 0%, 50%)", "#808080"),
        ("hsl(0, 300%, 50%)", "#ff0000"),
        ("hsla(0, 100%, 50%, 2)", "#ff0000"),
        ("hsl(0 100% 50% / 0.5)", "#ff000080"),
        ("REBECCAPURPLE", "#663399"),
        ("rgb(127.6, 0, 0)", "#800000"),
        ("rgb(1e2,0,0)", "#640000"),
    ] {
        cases.draw(
            &format!("color {value}"),
            &format!(r#"<rect width="100" height="100" style="fill:{value}"/>"#),
            &format!("50,50 {color}"),
        );
    }
    // Not colours: the declaration does not count.
    for value in [
        "rgb(1,2)",
        "rgb(1,2,3,4,5)",
        "rgb()",
        "rgb(a,b,c)",
        "#ggg",
        "#12345",
        "#",
        "hsl(1)",
        "rgb(1,2,3",
        "url(",
        "red blue",
        "\"red\"",
    ] {
        survives(
            value,
            wrapped(&format!(
                r#"<rect width="100" height="100" fill='{value}'/>"#
            ))
            .as_bytes(),
        );
    }
}

#[test]
fn gradients_of_every_kind() {
    let stops = r#"<stop offset="0" stop-color="black"/><stop offset="1" stop-color="red"/>"#;
    let draw_near = |name: &str, body: &str, probes: &str| {
        whole_within(name, &wrapped(body), (100, 100), probes, 5)
    };
    // 'color-interpolation' linearRGB: half way is 188.
    draw_near(
        "gradient in linear light",
        &format!(
            r#"<linearGradient id="g" color-interpolation="linearRGB">{stops}</linearGradient><rect width="100" height="100" fill="url(#g)"/>"#
        ),
        "50.2,50 #bc0000; 98,50 #fd0000",
    );
    // SVG 2: the inner circle of 'fr'; within it the first colour.
    draw_near(
        "radial with an inner circle",
        &format!(
            r#"<radialGradient id="g" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="50" fr="10">{stops}</radialGradient><rect width="100" height="100" fill="url(#g)"/>"#
        ),
        "50,50 #000000; 57,50 #000000; 80,50 #800000; 50,20 #800000; 2,2 #ff0000",
    );
    // SVG 1.1: a focus outside of the circle is moved to its edge. SVG 2 draws
    // a cone instead. Both: the first colour at the edge, by the focus.
    survives(
        "focus outside",
        wrapped(&format!(r#"<radialGradient id="g" fx="-3" fy="9">{stops}</radialGradient><rect width="100" height="100" fill="url(#g)"/>"#)).as_bytes(),
    );
    draw_near(
        "radial both focuses",
        &format!(
            r#"<radialGradient id="g" gradientUnits="userSpaceOnUse" cx="50" cy="50" r="50" fx="25" fy="50" spreadMethod="pad">{stops}</radialGradient><rect width="100" height="100" fill="url(#g)"/>"#
        ),
        "25,50 #000000; 62.5,50 #800000; 99,1 #ff0000",
    );
    // Attributes and stops come through a chain of references (13.2.4).
    draw_near(
        "gradient through references",
        &format!(
            r##"<linearGradient id="a">{stops}</linearGradient><linearGradient id="b" href="#a" gradientUnits="userSpaceOnUse" x1="0" x2="50"/><linearGradient id="g" xlink:href="#b" x1="50" x2="100"/><rect width="100" height="100" fill="url(#g)"/>"##
        ),
        "25,50 #000000; 75,50 #800000; 99,50 #fa0000",
    );
    draw_near(
        "radial from linear",
        &format!(
            r##"<linearGradient id="a" spreadMethod="reflect" gradientTransform="scale(0.5)">{stops}</linearGradient><radialGradient id="g" href="#a"/><rect width="100" height="100" fill="url(#g)"/>"##
        ),
        // Centre (25, 25), radius 25, mirrored from there.
        "37.5,25 #800000; 50,25 #ff0000; 62.5,25 #800000",
    );
    draw_all(&[
        (
            "gradient with its own empty stops",
            r##"<linearGradient id="a"><stop stop-color="red"/></linearGradient><linearGradient id="g" href="#a"><stop stop-color="blue"/></linearGradient><rect width="100" height="100" fill="url(#g)"/>"##,
            "50,50 #0000ff",
        ),
        // Offsets go up only: a smaller one counts as the one before.
        (
            "gradient falling offsets",
            r#"<linearGradient id="g"><stop offset="0.6" stop-color="red"/><stop offset="0.2" stop-color="blue"/></linearGradient><rect width="100" height="100" fill="url(#g)"/>"#,
            "55,50 #ff0000; 65,50 #0000ff",
        ),
        (
            "gradient odd offsets",
            r#"<linearGradient id="g"><stop offset="-1" stop-color="red"/><stop offset="50%" stop-color="red"/><stop offset="50%" stop-color="lime"/><stop offset="50%" stop-color="blue"/><stop offset="7" stop-color="blue"/></linearGradient><rect width="100" height="100" fill="url(#g)"/>"#,
            "3,50 #ff0000; 47,50 #ff0000; 53,50 #0000ff; 97,50 #0000ff",
        ),
        (
            "gradient on a stroke",
            r#"<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" x2="100"><stop offset="0.5" stop-color="red"/><stop offset="0.5" stop-color="blue"/></linearGradient><path d="M10 50H90" stroke="url(#g)" stroke-width="20"/>"#,
            "30,45 #ff0000; 70,55 #0000ff; 50,65 none",
        ),
        (
            "gradient with opacity",
            r#"<linearGradient id="g"><stop stop-color="red" stop-opacity="0.5"/></linearGradient><rect width="100" height="100" fill="url(#g)" fill-opacity="0.5"/>"#,
            "50,50 #ff000040",
        ),
        // A transform that cannot be inverted paints nothing, or the last
        // colour: only not both halves differently.
        (
            "gradient slanted in the box",
            r#"<linearGradient id="g" x2="1" y2="1"><stop offset="0.5" stop-color="red"/><stop offset="0.5" stop-color="blue"/></linearGradient><rect y="25" width="100" height="50" fill="url(#g)"/>"#,
            // The normal is squeezed with the box: the edge is its diagonal.
            "10,65 #ff0000; 70,35 #ff0000; 30,65 #0000ff; 90,35 #0000ff",
        ),
    ]);
    for bad in [
        r##"<linearGradient id="g" href="#g"/>"##,
        r##"<linearGradient id="g" href="#h"/><linearGradient id="h" href="#g"/>"##,
        r#"<radialGradient id="g" r="-1"><stop/><stop offset="1"/></radialGradient>"#,
        r#"<radialGradient id="g" fr="5"><stop/><stop offset="1"/></radialGradient>"#,
        r#"<radialGradient id="g" cx="1e30" r="1e-30"><stop/><stop offset="1"/></radialGradient>"#,
        r#"<linearGradient id="g" gradientTransform="scale(0)"><stop/><stop offset="1"/></linearGradient>"#,
        r#"<linearGradient id="g" x1="x"><stop offset="y"/><stop offset="1" stop-color="z"/></linearGradient>"#,
    ] {
        survives(
            bad,
            wrapped(&format!(
                r#"{bad}<rect width="100" height="100" fill="url(#g)"/>"#
            ))
            .as_bytes(),
        );
    }
}

#[test]
fn patterns_of_every_kind() {
    let mut cases = Cases::default();
    let square = r#"<rect width="10" height="10" fill="red"/>"#;
    let tiles = "5,5 #ff0000; 15,5 none; 5,15 none; 25,25 #ff0000; 85,45 #ff0000; 95,45 none";
    let filled =
        |pattern: &str| format!(r#"{pattern}<rect width="100" height="100" fill="url(#p)"/>"#);
    for (name, pattern, probes) in [
        ("through references", format!(r##"<pattern id="a" patternUnits="userSpaceOnUse" width="20" height="20">{square}</pattern><pattern id="b" href="#a"/><pattern id="p" xlink:href="#b"/>"##), tiles),
        ("with parts through references", format!(r##"<pattern id="a" width="50" height="50" viewBox="0 0 20 20">{square}</pattern><pattern id="p" href="#a" patternUnits="userSpaceOnUse" width="20" height="20"/>"##), tiles),
        ("with a fit", r#"<pattern id="p" patternUnits="userSpaceOnUse" width="20" height="40" viewBox="0 0 10 10" preserveAspectRatio="xMidYMin"><rect width="5" height="5" fill="red"/></pattern>"#.to_owned(), "5,5 #ff0000; 15,5 none; 5,15 none; 5,25 none; 5,45 #ff0000"),
        ("turned", format!(r#"<pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20" patternTransform="rotate(90)">{square}</pattern>"#), "5,5 none; 15,5 #ff0000; 5,15 none; 35,25 #ff0000; 25,25 none"),
        ("in a pattern", r#"<pattern id="q" patternUnits="userSpaceOnUse" width="4" height="4"><rect width="4" height="4" fill="red"/></pattern><pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20"><rect width="10" height="10" fill="url(#q)"/></pattern>"#.to_owned(), tiles),
        ("content in objectBoundingBox", r#"<pattern id="p" width="0.2" height="0.2" patternContentUnits="objectBoundingBox"><rect width="0.1" height="0.1" fill="red"/></pattern>"#.to_owned(), tiles),
        ("half transparent", r#"<pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20"><g opacity="0.5"><rect width="10" height="10" fill="red"/></g></pattern>"#.to_owned(), "5,5 #ff000080; 15,5 none; 25,25 #ff000080"),
    ] {
        cases.draw(&format!("pattern {name}"), &filled(&pattern), probes);
    }
    draw_all(&[
        (
            "pattern on a stroke",
            r#"<pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20"><rect width="10" height="20" fill="red"/></pattern><path d="M0 50H100" stroke="url(#p)" stroke-width="30"/>"#,
            "5,50 #ff0000; 15,50 none; 25,60 #ff0000; 25,70 none",
        ),
        (
            "pattern under a transform",
            r#"<pattern id="p" patternUnits="userSpaceOnUse" width="10" height="10"><rect width="5" height="5" fill="red"/></pattern><g transform="scale(2)"><rect width="50" height="50" fill="url(#p)"/></g>"#,
            tiles,
        ),
        (
            "pattern with fill opacity",
            r#"<pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20"><rect width="10" height="10" fill="red"/></pattern><rect width="100" height="100" fill="url(#p)" fill-opacity="0.5"/>"#,
            "5,5 #ff000080; 15,5 none",
        ),
        // The contents inherit from where the pattern stands, not where used.
        (
            "pattern and inheritance",
            r#"<g fill="red"><pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20"><rect width="10" height="10"/></pattern></g><g stroke="blue" fill="lime"><rect width="100" height="100" fill="url(#p)" stroke="none"/></g>"#,
            tiles,
        ),
        (
            "pattern with nothing in it",
            r#"<pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20"/><rect width="100" height="100" fill="url(#p)"/>"#,
            "50,50 none",
        ),
    ]);
    for bad in [
        r##"<pattern id="p" href="#p"/>"##,
        r#"<pattern id="p" width="1" height="1"><rect width="9" height="9" fill="url(#p)"/></pattern>"#,
        r#"<pattern id="p" patternUnits="userSpaceOnUse" width="0.0001" height="0.0001"><rect width="9" height="9"/></pattern>"#,
        r#"<pattern id="p" patternUnits="userSpaceOnUse" width="1e30" height="1e30"><rect width="9" height="9"/></pattern>"#,
        r#"<pattern id="p" width="-1" height="1"><rect width="9" height="9"/></pattern>"#,
        r#"<pattern id="p" width="1" height="1" patternTransform="scale(0)"><rect width="9" height="9"/></pattern>"#,
        r#"<pattern id="p" width="1" height="1" viewBox="0 0 0 0"><rect width="9" height="9"/></pattern>"#,
    ] {
        ends_soon(bad, &filled(bad));
    }
}

fn ends_soon(name: &str, body: &str) {
    let start = std::time::Instant::now();
    survives(name, wrapped(body).as_bytes());
    assert!(
        start.elapsed().as_secs() < 20,
        "{name}: {:?}",
        start.elapsed()
    );
}

#[test]
fn markers_of_every_kind() {
    let mut cases = Cases::default();
    // Section 11.6, further: a marker of 10 x 10 units, line width 1.
    let marked = |marker: &str, content: &str, line: &str| {
        format!(
            r#"<marker id="m" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20" {marker}>{content}</marker>{line}"#
        )
    };
    let square = r#"<rect width="20" height="20" fill="red"/>"#;
    for (name, marker, content, line, probes) in [
        (
            "cut off",
            "",
            r#"<rect x="-20" y="-20" width="60" height="60" fill="red"/>"#,
            r#"<path d="M0 0L40 40" marker-end="url(#m)"/>"#,
            "42,42 #ff0000; 57,57 #ff0000; 63,50 none; 37,55 none",
        ),
        (
            "visible",
            r#"overflow="visible""#,
            r#"<rect x="-20" y="-20" width="60" height="60" fill="red"/>"#,
            r#"<path d="M0 0L40 40" marker-end="url(#m)"/>"#,
            "22,22 #ff0000; 77,77 #ff0000; 83,50 none",
        ),
        (
            "in a view box that is not square",
            r#"viewBox="0 0 10 20""#,
            r#"<rect width="10" height="20" fill="red"/>"#,
            r#"<path d="M0 0L40 40" marker-end="url(#m)"/>"#,
            "43,42 #ff0000; 47,57 #ff0000; 37,50 none; 53,50 none",
        ),
        (
            "stretched",
            r#"viewBox="0 0 10 20" preserveAspectRatio="none""#,
            r#"<rect width="10" height="20" fill="red"/>"#,
            r#"<path d="M0 0L40 40" marker-end="url(#m)"/>"#,
            "42,42 #ff0000; 57,57 #ff0000; 63,50 none",
        ),
        // SVG 2: the start turned round.
        (
            "turned round at the start",
            r#"orient="auto-start-reverse""#,
            square,
            r#"<path d="M50 50H90" marker-start="url(#m)"/>"#,
            "48,48 #ff0000; 32,32 #ff0000; 55,55 none",
        ),
        (
            "the end is not turned round",
            r#"orient="auto-start-reverse""#,
            square,
            r#"<path d="M10 50H50" marker-end="url(#m)"/>"#,
            "52,52 #ff0000; 67,67 #ff0000",
        ),
        // Between a line to the right and one down: 45 degrees.
        (
            "at a corner",
            r#"orient="auto" refX="10" refY="10""#,
            square,
            r#"<path d="M10 50H50V90" fill="none" marker-mid="url(#m)"/>"#,
            "50,37.5 #ff0000; 62.5,50 #ff0000; 41,41 none; 59,59 none",
        ),
        (
            "at a closed corner",
            r#"orient="auto" refX="10" refY="10""#,
            square,
            r#"<path d="M50 50H90V90H50z" fill="none" marker-start="url(#m)"/>"#,
            "50,37.5 #ff0000; 37.5,50 #ff0000; 41,41 none; 59,59 none",
        ),
        // The direction of a curve at its end: down.
        (
            "on a curve",
            r#"orient="auto""#,
            square,
            r#"<path d="M10 10C50 10 50 10 50 50" fill="none" marker-end="url(#m)"/>"#,
            "48,52 #ff0000; 32,68 #ff0000; 55,60 none",
        ),
        (
            "on an arc",
            r#"orient="auto""#,
            square,
            r#"<path d="M10 10A40 40 0 0 1 50 50" fill="none" marker-end="url(#m)"/>"#,
            "48,52 #ff0000; 32,68 #ff0000; 55,60 none",
        ),
        (
            "on a quadratic curve",
            r#"orient="auto""#,
            square,
            r#"<path d="M10 10Q50 10 50 50" fill="none" marker-end="url(#m)"/>"#,
            "48,52 #ff0000; 32,68 #ff0000; 55,60 none",
        ),
        // A control point on the end gives no direction: the one before.
        (
            "on a curve that stops",
            r#"orient="auto""#,
            square,
            r#"<path d="M50 10C50 20 50 50 50 50" fill="none" marker-end="url(#m)"/>"#,
            "48,52 #ff0000; 32,68 #ff0000; 55,60 none",
        ),
        (
            "on a line",
            "",
            square,
            r#"<line x1="10" y1="10" x2="60" y2="60" marker-start="url(#m)" marker-end="url(#m)"/>"#,
            "12,12 #ff0000; 28,28 #ff0000; 62,62 #ff0000; 78,78 #ff0000; 45,45 none",
        ),
        (
            "on a polygon",
            "",
            square,
            r#"<polygon points="10,10 60,10 60,60" fill="none" marker-mid="url(#m)"/>"#,
            "62,12 #ff0000; 62,62 #ff0000; 15,15 none",
        ),
        // Not on shapes other than paths, lines and polygons.
        (
            "not on a rectangle",
            "",
            square,
            r#"<rect x="10" y="10" width="50" height="50" fill="none" marker="url(#m)"/>"#,
            "15,15 none; 65,15 none; 65,65 none",
        ),
        (
            "none",
            "",
            square,
            r#"<path d="M10 10L60 60" marker-end="none" marker-start="url(#nothing)"/>"#,
            "15,17 none; 65,65 none",
        ),
        (
            "on a point",
            "",
            square,
            r#"<path d="M50 50" marker-start="url(#m)"/>"#,
            "52,52 #ff0000; 67,67 #ff0000",
        ),
        (
            "without a stroke",
            "",
            square,
            r#"<path d="M0 0L50 50" fill="none" stroke="none" marker-end="url(#m)"/>"#,
            "52,52 #ff0000",
        ),
        (
            "of no size",
            r#"viewBox="0 0 0 0""#,
            square,
            r#"<path d="M0 0L50 50" marker-end="url(#m)"/>"#,
            "60,60 none",
        ),
        (
            "with angle units",
            r#"orient="0.25turn""#,
            square,
            r#"<path d="M10 50H50" marker-end="url(#m)"/>"#,
            "48,52 #ff0000; 32,68 #ff0000; 55,60 none",
        ),
        (
            "on a transformed line",
            "",
            square,
            r#"<g transform="translate(20 20) scale(2)"><path d="M0 0H10" marker-end="url(#m)"/></g>"#,
            "42,22 #ff0000; 77,57 #ff0000; 83,30 none",
        ),
    ] {
        cases.draw(
            &format!("marker {name}"),
            &marked(marker, content, line),
            probes,
        );
    }
    survives(
        "marker in itself",
        wrapped(&marked(
            "",
            r#"<path d="M0 0L9 9" marker-end="url(#m)"/>"#,
            r#"<path d="M0 0L9 9" marker-end="url(#m)"/>"#,
        ))
        .as_bytes(),
    );
}

#[test]
fn embedded_data() {
    let mut cases = Cases::default();
    // RFC 2397: base 64 or percent signs, with parameters and without.
    let inner = "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='10' height='10' fill='blue'/></svg>";
    let escaped: String = inner.bytes().map(|byte| format!("%{byte:02X}")).collect();
    let partly = inner
        .replace('<', "%3C")
        .replace('>', "%3E")
        .replace('#', "%23");
    let encoded = base64(inner.as_bytes());
    let image = |href: &str| format!(r#"<image width="100" height="100" href="{href}"/>"#);
    let blue = "5,5 #0000ff; 95,95 #0000ff";
    for (name, href) in [
        ("percent", format!("data:image/svg+xml,{escaped}")),
        ("percent in part", format!("data:image/svg+xml,{partly}")),
        (
            "with a character set",
            format!("data:image/svg+xml;charset=utf-8,{partly}"),
        ),
        ("named utf8", format!("data:image/svg+xml;utf8,{partly}")),
        (
            "character set and base 64",
            format!("data:image/svg+xml;charset=utf-8;base64,{encoded}"),
        ),
        (
            "no padding",
            format!(
                "data:image/svg+xml;base64,{}",
                encoded.trim_end_matches('=')
            ),
        ),
        (
            "escaped base 64",
            format!(
                "data:image/svg+xml;base64,{}",
                encoded
                    .replace('+', "%2B")
                    .replace('/', "%2F")
                    .replace('=', "%3D")
            ),
        ),
        (
            "capital scheme",
            format!("DATA:image/svg+xml;base64,{encoded}"),
        ),
    ] {
        cases.draw(&format!("data {name}"), &image(&href), blue);
    }
    let png = base64(&small_png());
    // The type may be wrong or missing: pictures are known by their content.
    for (name, href) in [
        ("PNG called JPEG", format!("data:image/jpeg;base64,{png}")),
        ("spaces around", format!(" data:image/png;base64,{png} ")),
    ] {
        cases.draw(
            &format!("data {name}"),
            &image(&href),
            "50,25 #ff0000; 50,75 #00ff00",
        );
    }
    draw_all(&[
        (
            "picture at its own size",
            &format!(r#"<image x="10" y="10" href="data:image/png;base64,{png}"/>"#),
            "12,12 #ff0000; 48,48 #00ff00; 53,30 none; 30,53 none",
        ),
        (
            "picture of a given width",
            &format!(r#"<image width="80" href="data:image/png;base64,{png}"/>"#),
            "3,3 #ff0000; 77,77 #00ff00; 83,30 none; 30,83 none",
        ),
        (
            "picture turned",
            &format!(
                r#"<image x="-50" y="-50" width="100" height="100" transform="translate(50 50) rotate(90)" href="data:image/png;base64,{png}"/>"#
            ),
            "25,50 #00ff00; 75,50 #ff0000",
        ),
        (
            "picture in a mask",
            &format!(
                r#"<mask id="m" maskUnits="userSpaceOnUse" width="100" height="100"><image width="100" height="100" href="data:image/png;base64,{png}"/></mask><rect width="100" height="100" fill="blue" mask="url(#m)"/>"#
            ),
            // Luminance of red .2125, of green .7154.
            "50,25 #0000ff36; 50,75 #0000ffb6",
        ),
        (
            "picture in a pattern",
            &format!(
                r#"<pattern id="p" patternUnits="userSpaceOnUse" width="50" height="50"><image width="50" height="50" href="data:image/png;base64,{png}"/></pattern><rect width="100" height="100" fill="url(#p)"/>"#
            ),
            "25,10 #ff0000; 25,40 #00ff00; 75,60 #ff0000; 75,90 #00ff00",
        ),
    ]);
    // A drawing in a drawing in itself, and damaged data.
    let mut deep = inner.to_owned();
    for _ in 0..6 {
        deep = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="10" height="10" href="data:image/svg+xml;base64,{}"/></svg>"#,
            base64(deep.as_bytes())
        );
    }
    survives("deep pictures", deep.as_bytes());
    for bad in [
        "data:",
        "data:,",
        "data:image/png;base64,",
        "data:image/png;base64,AAAA",
        "data:image/svg+xml,%3",
        "data:image/svg+xml,%zz",
        "data:image/svg+xml,&lt;svg",
        "data:;base64,=====",
    ] {
        survives(bad, wrapped(&image(bad)).as_bytes());
    }
}

#[test]
fn sizes_without_numbers() {
    // Section 7.2; CSS 2.1 section 10.3.2 for what is missing.
    let red = r#"<rect x="-999" y="-999" width="9999" height="9999" fill="red"/>"#;
    let file = |attributes: &str| {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}>{red}</svg>"#)
    };
    for (attributes, size) in [
        (r#"width="80" viewBox="0 0 40 20""#, (80, 40)),
        (r#"height="80" viewBox="0 0 40 20""#, (160, 80)),
        (r#"width="80" height="auto" viewBox="0 0 40 20""#, (80, 40)),
        (r#"style="width:60px;height:30px""#, (60, 30)),
        (r#"width="60" height="30" viewBox="0 0 0 0""#, (60, 30)),
        (r#"width="60" height="30" viewBox="nonsense""#, (60, 30)),
        (r#"viewBox="-20 -10 40.0 2e1""#, (40, 20)),
    ] {
        let text = file(attributes);
        let (width, height) = crystal_image::svg_size(text.as_bytes())
            .unwrap_or_else(|| panic!("{attributes}: no size"));
        assert!(
            (width - size.0 as f32).abs() < 0.01 && (height - size.1 as f32).abs() < 0.01,
            "{attributes}: {width}x{height}, not {size:?}"
        );
    }
    // Nothing at all: the size is up to the program, but it is one.
    for attributes in [
        "",
        r#"width="100%" height="100%""#,
        r#"width="50%""#,
        r#"width="x" height="""#,
    ] {
        if let Some((width, height)) = crystal_image::svg_size(file(attributes).as_bytes()) {
            assert!(
                width >= 1.0 && height >= 1.0 && width < 1e5 && height < 1e5,
                "{attributes}: {width}x{height}"
            );
        }
    }
    // Drawings of no size, or none that could be had.
    for attributes in [
        r#"width="0" height="50""#,
        r#"width="-5" height="50""#,
        r#"width="1e30" height="1e30""#,
        r#"width="1e-30" height="5""#,
        r#"width="NaN" height="inf""#,
        r#"viewBox="0 0 1e30 1e-30""#,
    ] {
        survives(attributes, file(attributes).as_bytes());
    }
}

#[test]
fn style_sheets_further() {
    let mut cases = Cases::default();
    let rect = r#"<g id="p" class="q"><circle r="0"/><rect id="i" class="c-1 other" width="100" height="100" fill="red" data-x="one two" lang="en-GB"/></g>"#;
    for (name, style) in [
        // CSS 2.1 chapter 5.
        ("sibling", "circle + rect{fill:green}"),
        ("not a sibling", "rect{fill:green} rect + rect{fill:blue}"),
        ("attribute word", "rect[data-x~=\"two\"]{fill:green}"),
        ("attribute dash", "rect[lang|=en]{fill:green}"),
        (
            "attribute not that word",
            "rect{fill:green} rect[data-x~=\"tw\"]{fill:blue}",
        ),
        ("three levels", "svg g.q > rect{fill:green}"),
        ("id and class", "#p .c-1{fill:green}"),
        ("id on an element", "rect#i.other{fill:green}"),
        (
            "specificity adds up",
            "#p rect{fill:green} #i{fill:blue} .q #i{fill:green}",
        ),
        ("escapes", r".c\-1{fill:green}"),
        (
            "quotes and braces",
            "rect[data-x=\"}\"]{fill:blue} rect{fill:green}",
        ),
        (
            "important order",
            "rect{fill:green !important} rect{fill:blue !important; fill:green !important}",
        ),
        (
            "important with spaces",
            "rect{fill:green ! important} #i{fill:blue}",
        ),
        ("empty rules", "rect{} {} ; rect{fill:green}"),
        (
            "unknown at rule with a block",
            "@supports (x:y){rect{fill:blue}} @keyframes a{from{fill:blue}} rect{fill:green}",
        ),
        (
            "selector of a list in error",
            "rect:{fill:blue} rect{fill:green}",
        ),
        ("an unclosed rule", "rect{fill:green"),
        ("an unclosed comment", "rect{fill:green} /* rect{fill:blue}"),
        ("legacy comment marks", "&lt;!-- rect{fill:green} --&gt;"),
        // Selectors 3, in files of drawing programs.
        ("attribute start", "rect[data-x^=\"one\"]{fill:green}"),
        ("attribute end", "rect[data-x$=\"two\"]{fill:green}"),
        ("attribute part", "rect[data-x*=\"e t\"]{fill:green}"),
    ] {
        let style = style.replace('>', "&gt;").replace("&amp;", "&");
        cases.draw(
            &format!("css {name}"),
            &format!("<style>{style}</style>{rect}"),
            "50,50 #008000",
        );
    }
    draw_all(&[
        (
            "css two sheets",
            r#"<style>rect{fill:red}</style><style>rect{fill:green}</style><rect width="100" height="100"/>"#,
            "50,50 #008000",
        ),
        // Media for the screen count, others do not.
        (
            "css media",
            r#"<style media="print">rect{fill:red}</style><style>@media print{rect{fill:red}} @media screen{rect{fill:green}}</style><rect width="100" height="100"/>"#,
            "50,50 #008000",
        ),
        (
            "marker shorthand",
            r#"<marker id="m" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20"><rect width="20" height="20" fill="red"/></marker><path d="M10 10L50 50" style="marker:url(#m)"/>"#,
            "12,12 #ff0000; 67,67 #ff0000",
        ),
        // 14.3.2 of SVG 1.1 and SVG 2, 13.8: every order of three.
        (
            "paint order of a marker",
            r#"<marker id="m" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20" refX="10" refY="10"><rect width="20" height="20" fill="red"/></marker><path d="M50 0V50" stroke="blue" stroke-width="10" marker-end="url(#m)" paint-order="markers"/>"#,
            "50,45 #0000ff; 42,45 #ff0000; 50,55 #ff0000",
        ),
        (
            "paint order fill last",
            r#"<rect x="30" y="30" width="40" height="40" fill="blue" stroke="red" stroke-width="20" paint-order="stroke markers fill"/>"#,
            "25,50 #ff0000; 35,50 #0000ff",
        ),
        (
            "paint order fill first",
            r#"<rect x="30" y="30" width="40" height="40" fill="blue" stroke="red" stroke-width="20" paint-order="fill"/>"#,
            "25,50 #ff0000; 35,50 #ff0000",
        ),
        // SVG 2: strokes that keep their width.
        (
            "stroke that does not scale",
            r#"<path d="M0 5H10" transform="scale(10)" stroke="red" stroke-width="10" vector-effect="non-scaling-stroke"/>"#,
            // At three times the size it is 10 of the screen, so less here.
            "50,50 #ff0000; 50,40 none; 50,60 none",
        ),
    ]);
}

#[test]
fn documents_further() {
    let mut cases = Cases::default();
    let red = r#"<rect width="100" height="100" fill="red"/>"#;
    let open = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">"#;
    let probe = "50,50 #ff0000";
    for (name, text) in [
        (
            "entity in an attribute",
            format!(
                "<!DOCTYPE svg [<!ENTITY c \"red\">]>{}",
                format!("{open}{red}</svg>").replace("\"red\"", "\"&c;\"")
            ),
        ),
        (
            "first entity counts",
            format!(
                "<!DOCTYPE svg [<!ENTITY c \"red\"><!ENTITY c \"blue\">]>{}",
                format!("{open}{red}</svg>").replace("\"red\"", "\"&c;\"")
            ),
        ),
        (
            "other declarations",
            format!(
                "<!DOCTYPE svg [\n<!-- ] > --><!ELEMENT svg ANY><!ATTLIST rect x CDATA \"5>\"><!NOTATION n SYSTEM \"x\"><?pi ]> ?><!ENTITY % p \"x\">\n]>{open}{red}</svg>"
            ),
        ),
        (
            "prefix inside",
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:s="http://www.w3.org/2000/svg" width="100" height="100">{}</svg>"#,
                red.replace("<rect", "<s:rect")
            ),
        ),
        (
            "namespace changed inside",
            format!(
                r#"{open}<x xmlns="http://example.org/">{}</x>{red}</svg>"#,
                red.replace("red", "blue")
            ),
        ),
        (
            "line ends in attributes",
            format!("{open}<rect width=\"100\"\r\nheight=\"100\" fill=\"\nred\t\"/></svg>"),
        ),
        (
            "greater sign in an attribute",
            format!("{open}<desc title=\"a > b\"/>{red}</svg>"),
        ),
        ("text around", format!("{open} a ]] b {red} c </svg>")),
        (
            "script",
            format!("{open}<script><![CDATA[ if (a < b) {{ </rect> }} ]]></script>{red}</svg>"),
        ),
        (
            "animation",
            format!(
                "{open}<rect width=\"100\" height=\"100\" fill=\"red\"><animate attributeName=\"fill\" to=\"blue\"/><set attributeName=\"width\" to=\"0\"/></rect></svg>"
            ),
        ),
        (
            "foreign object",
            format!(
                "{open}{red}<foreignObject width=\"100\" height=\"100\"><p xmlns=\"http://www.w3.org/1999/xhtml\">x</p></foreignObject></svg>"
            ),
        ),
    ] {
        cases.whole(&format!("xml {name}"), &text, (100, 100), probe, 2);
    }
    // XML 1.0, 4.3.3: every reader knows UTF-8 and UTF-16.
    let text = format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>{open}{red}</svg>");
    for big in [false, true] {
        let bytes: Vec<u8> = std::iter::once(0xfeff)
            .chain(text.encode_utf16())
            .flat_map(|unit| {
                if big {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                }
            })
            .collect();
        let image = render("UTF-16", &bytes, 1.0);
        compare(
            &format!("xml UTF-16, big {big}"),
            &image,
            (100, 100),
            probe,
            2,
        );
    }
    // Latin-1 letters where they do not matter.
    let mut latin =
        format!("<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>{open}<title>").into_bytes();
    latin.extend([0xe9, 0xfc]);
    latin.extend(format!("</title>{red}</svg>").into_bytes());
    let image = render("latin", &latin, 1.0);
    compare("xml ISO-8859-1", &image, (100, 100), probe, 2);
    // Errors that XML calls fatal: refused, or drawn up to there.
    for bad in [
        format!("{open}<rect x=\"1\" x=\"2\"/></svg>"),
        format!("{open}<rect x=1/></svg>"),
        format!("{open}<rect x/></svg>"),
        format!("{open}&nothing;</svg>"),
        format!("{open}&#0;&#xffffffff;&#x;&;</svg>"),
        format!("{open}<a:b/></svg>"),
        format!("{open}<!-- a -- b --></svg>"),
        format!("{open}<![CDATA[ x</svg>"),
        format!("{open}<g></svg></g>"),
        format!("{open}</svg><svg/>"),
        format!("{open}<1a/></svg>"),
        "<!DOCTYPE svg [<!ENTITY a \"<g>\">]><svg xmlns=\"http://www.w3.org/2000/svg\">&a;</svg>"
            .to_owned(),
        "<!DOCTYPE svg [".to_owned(),
        "<!DOCTYPE svg [<!ENTITY".to_owned(),
        "<!DOCTYPE svg [<!ENTITY a".to_owned(),
        "<!DOCTYPE".to_owned(),
        "<?xml".to_owned(),
        "<".to_owned(),
    ] {
        survives(&bad, bad.as_bytes());
    }
}

#[test]
fn paths_at_their_limits() {
    let red = "50,50 #ff0000";
    draw_all(&[
        // 8.3.8 and F.6: arcs whose radii are too small grow; of 0, a line.
        (
            "arc of small radii",
            r#"<path d="M20 50A1 1 0 0 1 80 50Z" fill="red"/>"#,
            "50,30 #ff0000; 50,55 none; 50,17 none",
        ),
        (
            "arc of negative radii",
            r#"<path d="M20 50A-30 -30 0 0 1 80 50Z" fill="red"/>"#,
            "50,30 #ff0000; 50,55 none",
        ),
        (
            "arc of no radius",
            r#"<path d="M20 20A0 30 0 0 1 80 20L80 80H20Z" fill="red"/>"#,
            "50,50 #ff0000; 50,15 none",
        ),
        (
            "arc to the same point",
            r#"<path d="M20 20H80V80A10 10 0 1 1 80 80H20Z" fill="red"/>"#,
            "50,50 #ff0000; 85,80 none",
        ),
        (
            "arc flags run together",
            r#"<path d="M20 50a30 30 0 0160 0z" fill="red"/>"#,
            "50,30 #ff0000; 50,55 none",
        ),
        (
            "arc in a turned ellipse",
            r#"<path d="M50 10A40 20 90 0 1 50 90A40 20 90 0 1 50 10" fill="red"/>"#,
            "50,50 #ff0000; 50,15 #ff0000; 67,50 #ff0000; 73,50 none; 33,50 #ff0000; 27,50 none",
        ),
        // A stroke of a path back onto itself, and of a single point (11.4).
        (
            "stroke there and back",
            r#"<path d="M20 50H80H20" fill="none" stroke="red" stroke-width="20" stroke-linejoin="round"/>"#,
            "50,50 #ff0000; 86,50 #ff0000; 14,50 none",
        ),
        (
            "round point",
            r#"<path d="M50 50z" stroke="red" stroke-width="40" stroke-linecap="round"/>"#,
            red,
        ),
        (
            "square point",
            r#"<path d="M50 50h0" stroke="red" stroke-width="40" stroke-linecap="square"/>"#,
            "50,50 #ff0000; 33,33 #ff0000",
        ),
        (
            "butt point",
            r#"<path d="M50 50h0" stroke="red" stroke-width="40"/>"#,
            "50,50 none; 45,45 none",
        ),
        // SVG 2: the length the author states scales the dashes.
        (
            "dashes by the stated length",
            r#"<path d="M0 50H100" pathLength="10" stroke="red" stroke-width="10" stroke-dasharray="1 1"/>"#,
            "5,50 #ff0000; 15,50 none; 25,50 #ff0000",
        ),
        (
            "dash on a circle",
            r#"<circle cx="50" cy="50" r="40" fill="none" stroke="red" stroke-width="10" pathLength="4" stroke-dasharray="1 3"/>"#,
            // From three o'clock, clockwise.
            "78,78 #ff0000; 78,22 none; 22,22 none; 22,78 none",
        ),
        (
            "dash with negative offset",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="20 20" stroke-dashoffset="-10"/>"#,
            "5,50 none; 20,50 #ff0000; 35,50 none; 60,50 #ff0000",
        ),
        (
            "dash in per cent",
            r#"<path d="M0 50H100" stroke="red" stroke-width="10" stroke-dasharray="20%"/>"#,
            "10,50 #ff0000; 30,50 none; 50,50 #ff0000",
        ),
        // 11.4: past the limit a mitre becomes a bevel.
        (
            "mitre limit of one",
            r#"<path d="M20 80V30H80" fill="none" stroke="red" stroke-width="20" stroke-miterlimit="1"/>"#,
            "12,22 none; 17,28 #ff0000; 30,22 #ff0000",
        ),
        (
            "thin lines keep to their place",
            r#"<path d="M50 0V100" stroke="red" stroke-width="0"/>"#,
            "50,50 none; 49,50 none",
        ),
        (
            "negative stroke",
            r#"<path d="M0 50H100" stroke="red" stroke-width="-5"/><rect y="80" width="100" height="20" fill="blue"/>"#,
            "50,90 #0000ff",
        ),
    ]);
    for bad in [
        "M1e38 1e38L-1e38 -1e38 3e38 0",
        "M0 0A1e30 1e30 0 0 1 5 5",
        "M0 0A1e-30 1e-30 0 0 1 5 5",
        "M0 0C1e30 0 0 1e30 5 5",
        "M0 0L1e999 5",
        "M0 0A5 5 0 2 1 9 9",
        "M0 0L5",
        "5 5",
        "M",
        "Z",
        "MM0 0",
        "M0 0S",
        "M0 0zzzzz",
        "M0 0T5 5T5 5",
    ] {
        ends_soon(
            bad,
            &format!(
                r#"<path d="{bad}" stroke="red" stroke-width="9" stroke-dasharray="0.001" fill="blue"/>"#
            ),
        );
    }
}

#[test]
fn geometry_by_css() {
    // SVG 2, 7.7 and 7.8: these are properties too, stronger than attributes.
    draw_all(&[
        (
            "css rect",
            r#"<rect width="5" height="5" fill="red" style="x:20px;y:30px;width:40px;height:20px"/>"#,
            "22,32 #ff0000; 57,47 #ff0000; 2,2 none; 63,40 none",
        ),
        (
            "css round corners",
            r#"<rect width="60" height="60" fill="red" style="rx:20px;ry:20px"/>"#,
            "2,2 none; 30,2 #ff0000",
        ),
        (
            "css circle",
            r#"<circle fill="red" style="cx:50px;cy:40px;r:20px"/>"#,
            "50,40 #ff0000; 50,22 #ff0000; 50,63 none",
        ),
        (
            "css ellipse",
            r#"<style>ellipse{cx:50px;cy:50px;rx:40px;ry:10px}</style><ellipse fill="red"/>"#,
            "12,50 #ff0000; 50,57 #ff0000; 50,63 none",
        ),
        (
            "css path",
            r#"<path fill="red" style="d:path('M20 20H80V80H20z')"/>"#,
            "50,50 #ff0000; 17,50 none",
        ),
        // SVG 2: 'auto' for one radius is the other.
        (
            "ellipse of one radius",
            r#"<ellipse cx="50" cy="50" rx="30" fill="red"/>"#,
            "50,50 #ff0000; 50,23 #ff0000; 50,17 none",
        ),
    ]);
}

#[test]
fn paint_of_the_context() {
    // SVG 2, 13.2: in a marker, or below 'use', the paint of what refers to it.
    draw_all(&[
        (
            "context-stroke in a marker",
            r#"<marker id="m" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20"><rect width="20" height="20" fill="context-stroke"/></marker><path d="M0 0L40 40" fill="lime" stroke="red" marker-end="url(#m)"/>"#,
            "42,42 #ff0000; 57,57 #ff0000",
        ),
        (
            "context-fill in a marker",
            r#"<marker id="m" markerUnits="userSpaceOnUse" markerWidth="20" markerHeight="20"><rect width="20" height="20" fill="context-fill"/></marker><path d="M0 0L40 40" fill="lime" stroke="red" marker-end="url(#m)"/>"#,
            "42,42 #00ff00; 57,57 #00ff00",
        ),
        (
            "context paint below use",
            r##"<defs><rect id="r" x="20" y="20" width="60" height="60" fill="context-stroke" stroke="context-fill" stroke-width="20"/></defs><use href="#r" fill="lime" stroke="red"/>"##,
            "50,50 #ff0000; 20,50 #00ff00",
        ),
        (
            "context paint without a context",
            r#"<rect width="100" height="50" fill="context-fill"/><rect y="50" width="100" height="50" fill="blue"/>"#,
            "50,25 none; 50,75 #0000ff",
        ),
    ]);
}

#[test]
fn root_and_visibility_further() {
    // SVG 2, 13.5: 'visibility: collapse' hides graphics elements like
    // 'hidden', while descendants with 'visibility: visible' still paint.
    draw_all(&[
        (
            "visibility collapse with visible child",
            r#"<g visibility="collapse"><rect width="50" height="100" fill="red"/><rect x="50" width="50" height="100" fill="lime" visibility="visible"/></g>"#,
            "25,50 none; 75,50 #00ff00",
        ),
        (
            "currentColor on stop and flood",
            r#"<g color="lime"><linearGradient id="g"><stop stop-color="currentColor"/></linearGradient><rect width="50" height="100" fill="url(#g)"/><filter id="f" x="0" y="0" width="1" height="1" color-interpolation-filters="sRGB"><feFlood flood-color="currentColor"/></filter><rect x="50" width="50" height="100" filter="url(#f)"/></g>"#,
            "25,50 #00ff00; 75,50 #00ff00",
        ),
    ]);
    // Root <svg> attributes: display="none", visibility="hidden", opacity,
    // clip-path.
    let mut cases = Cases::default();
    for (name, doc, probes) in [
        (
            "root display none",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" display="none"><rect width="100" height="100" fill="red"/></svg>"#,
            "50,50 none",
        ),
        (
            "root visibility hidden with visible child",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" visibility="hidden"><rect width="50" height="100" fill="red"/><rect x="50" width="50" height="100" fill="lime" visibility="visible"/></svg>"#,
            "25,50 none; 75,50 #00ff00",
        ),
        (
            "root opacity",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" opacity="0.5"><rect width="100" height="100" fill="red"/></svg>"#,
            "50,50 #ff000080",
        ),
        (
            "root clip-path",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" clip-path="url(#c)"><clipPath id="c"><rect width="50" height="100"/></clipPath><rect width="100" height="100" fill="red"/></svg>"#,
            "25,50 #ff0000; 75,50 none",
        ),
    ] {
        cases.whole(name, doc, (100, 100), probes, 1);
    }
}
