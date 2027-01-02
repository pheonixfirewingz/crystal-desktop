//! WebP animation, RFC 9649 sections 2.7.1.1 and 2.7.2.
//!
//! Crystal's own choices, which the RFC allows: the canvas starts transparent
//! and is disposed to transparent (the background colour is "a hint"), and
//! delays of 10 ms or less become 100 ms.

use crystal_image::decode_picture;

use crate::common::*;
use crate::vp8l_writer::*;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const CLEAR: [u8; 4] = [0; 4];

const OVERWRITE: u8 = 2;
const DISPOSE: u8 = 1;

fn anim(loops: u16) -> Vec<u8> {
    let [low, high] = loops.to_le_bytes();
    chunk(b"ANIM", &[10, 200, 90, 255, low, high]) // a background that must not show
}

/// An 'ANMF' chunk. `left` and `top` are in pixels and must be even: the file
/// holds half of them.
fn anmf(
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    delay: u32,
    flags: u8,
    data: &[Vec<u8>],
) -> Vec<u8> {
    let mut payload = Vec::new();
    for field in [left / 2, top / 2, width - 1, height - 1, delay] {
        payload.extend(&field.to_le_bytes()[..3]);
    }
    payload.push(flags);
    payload.extend(data.concat());
    chunk(b"ANMF", &payload)
}

fn frame(left: u32, top: u32, delay: u32, flags: u8, image: &Rgba) -> Vec<u8> {
    anmf(
        left,
        top,
        image.width,
        image.height,
        delay,
        flags,
        &[chunk(b"VP8L", &plain_lossless(image))],
    )
}

fn animation(width: u32, height: u32, loops: u16, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut chunks = vec![
        vp8x(VP8X_ANIMATION | VP8X_ALPHA, width, height),
        anim(loops),
    ];
    chunks.extend_from_slice(frames);
    webp(&chunks)
}

#[test]
fn offsets_blending_and_disposal() {
    let square = |color| Rgba::filled(2, 3, color);
    let mut hole = Rgba::filled(4, 4, GREEN);
    hole.pixels[5] = CLEAR;
    hole.pixels[10] = [200, 100, 50, 0]; // transparent, though it has a colour
    let file = animation(
        8,
        7,
        0,
        &[
            frame(2, 4, 40, 0, &square(RED)),
            frame(4, 2, 50, DISPOSE, &hole),
            frame(0, 0, 60, OVERWRITE, &hole),
            frame(6, 4, 70, 0, &square(BLUE)),
        ],
    );
    let mut canvas = Rgba::transparent(8, 7);
    canvas.put(2, 4, &square(RED));
    let first = canvas.clone();
    // Blended: the holes keep what was there, which is nothing here.
    let mut second = canvas.clone();
    let mut shown = hole.clone();
    shown.pixels[10] = CLEAR;
    second.put(4, 2, &shown);
    // Only the frame's rectangle is cleared, to transparent.
    canvas.put(4, 2, &Rgba::transparent(4, 4));
    canvas.put(0, 0, &shown);
    let third = canvas.clone();
    canvas.put(6, 4, &square(BLUE));
    check_animation(
        "webp animation",
        &file,
        0,
        &[(first, 40), (second, 50), (third, 60), (canvas, 70)],
    );
}

#[test]
fn transparent_pixels_blend_or_overwrite() {
    let base = Rgba::from_fn(6, 4, |x, y| [x as u8 * 40, y as u8 * 60, 99, 255]);
    let holes = Rgba::from_fn(6, 4, |x, y| {
        if (x + y) % 2 == 0 {
            [1, 2, 3, 0]
        } else {
            [250, 1, 2, 255]
        }
    });
    let blended = Rgba::from_fn(6, 4, |x, y| {
        if (x + y) % 2 == 0 {
            base.at(x, y)
        } else {
            holes.at(x, y)
        }
    });
    let overwritten = Rgba::from_fn(6, 4, |x, y| {
        if (x + y) % 2 == 0 {
            CLEAR
        } else {
            holes.at(x, y)
        }
    });
    let file = animation(
        6,
        4,
        0,
        &[frame(0, 0, 20, 0, &base), frame(0, 0, 20, 0, &holes)],
    );
    check_animation("webp blend", &file, 0, &[(base.clone(), 20), (blended, 20)]);
    let file = animation(
        6,
        4,
        0,
        &[
            frame(0, 0, 20, 0, &base),
            frame(0, 0, 20, OVERWRITE, &holes),
        ],
    );
    check_animation("webp overwrite", &file, 0, &[(base, 20), (overwritten, 20)]);
}

#[test]
fn half_transparent_pixels_blend_by_the_formula() {
    // 2.7.1.1: blend.A = src.A + dst.A * (1 - src.A / 255), and
    // blend.RGB = (src.RGB * src.A + dst.RGB * dst.A * (1 - src.A / 255)) / blend.A
    // The RFC also says blending SHOULD be done in linear light; no common
    // decoder does, and neither does this expectation.
    // Multiplied by blend.A / 255 for premultiplied pixels, the second line is
    // (src.RGB * src.A + dst.RGB * dst.A * (1 - src.A / 255)) / 255.
    // The rounding is not specified. Both pictures are held as rounded
    // premultiplied pixels, half a step off at most each, and the sum is
    // rounded once more, so up to one and a half steps from the true value.
    let below = noise(64, 64, 60);
    let above = noise(64, 64, 61);
    let frames = [frame(0, 0, 20, 0, &below), frame(0, 0, 20, 0, &above)];
    let picture = decode("webp half transparent", &animation(64, 64, 0, &frames));
    assert_eq!(picture.frames.len(), 2);
    assert_image("webp half transparent", &picture.frames[0].image, &below, 0);
    for (at, &got) in picture.frames[1].image.pixels.iter().enumerate() {
        let (s, d) = (
            above.pixels[at].map(f64::from),
            below.pixels[at].map(f64::from),
        );
        let kept = d[3] * (1.0 - s[3] / 255.0);
        let channel = |c: usize| (s[c] * s[3] + d[c] * kept) / 255.0;
        let want = [channel(0), channel(1), channel(2), s[3] + kept];
        for (got, want) in from_argb(got).into_iter().zip(want) {
            let off = (f64::from(got) - want).abs();
            assert!(off <= 1.5, "pixel {at}: expected {want:.2}, got {got}");
        }
    }
}

#[test]
fn loop_counts() {
    // 2.7.1.1: "The number of times to loop the animation. If it is 0, this
    // means infinitely", and 2.7.2: Loop Count - 1 repeats, so Loop Count plays.
    let [red, blue] = [RED, BLUE].map(|color| Rgba::filled(2, 2, color));
    for loops in [0, 1, 2, 300, 65535] {
        let file = animation(
            2,
            2,
            loops,
            &[frame(0, 0, 30, 0, &red), frame(0, 0, 30, 0, &blue)],
        );
        let want = [(red.clone(), 30), (blue.clone(), 30)];
        check_animation(
            &format!("webp {loops} loops"),
            &file,
            u32::from(loops),
            &want,
        );
    }
}

#[test]
fn delays() {
    // 24-bit milliseconds; Crystal raises 10 ms or less to 100 ms.
    let image = Rgba::filled(1, 1, RED);
    let stored = [0, 1, 10, 11, 16, 1000, 0xff_ffff];
    let frames: Vec<_> = stored
        .iter()
        .map(|&delay| frame(0, 0, delay, 0, &image))
        .collect();
    let want = [100, 100, 100, 11, 16, 1000, 0xff_ffff].map(|delay| (image.clone(), delay));
    check_animation("webp delays", &animation(1, 1, 0, &frames), 0, &want);
}

#[test]
fn lossy_frames_with_alpha_and_unknown_chunks() {
    // 2.7.1.1: frame data is an optional 'ALPH', a bitstream, then unknown
    // chunks, each padded. The lossy picture is 15x17, at an offset.
    let vp8 = chunk(b"VP8 ", &webp_chunk(&data("lossy_15x17.webp"), b"VP8 "));
    let picture = expected("lossy_15x17.png");
    let alpha: Vec<u8> = (0..15 * 17)
        .map(|at| if at % 3 == 0 { 0 } else { 255 })
        .collect();
    let mut punched = picture.clone();
    for (pixel, &alpha) in punched.pixels.iter_mut().zip(&alpha) {
        if alpha == 0 {
            *pixel = CLEAR;
        }
    }
    let alph = chunk(b"ALPH", &[&[0][..], &alpha].concat());
    let unknown = chunk(b"zzzz", &[1, 2, 3]);
    let green = Rgba::filled(20, 20, GREEN);
    let file = animation(
        20,
        20,
        2,
        &[
            anmf(4, 2, 15, 17, 80, 0, &[vp8, unknown.clone()]),
            frame(0, 0, 80, 0, &green),
            anmf(
                4,
                2,
                15,
                17,
                80,
                0,
                &[
                    alph,
                    chunk(b"VP8 ", &webp_chunk(&data("lossy_15x17.webp"), b"VP8 ")),
                    unknown,
                ],
            ),
        ],
    );
    let mut first = Rgba::transparent(20, 20);
    first.put(4, 2, &picture);
    let mut last = green.clone();
    for (at, pixel) in punched.pixels.iter().enumerate() {
        if pixel[3] == 255 {
            last.put(
                4 + at as u32 % 15,
                2 + at as u32 / 15,
                &Rgba::filled(1, 1, *pixel),
            );
        }
    }
    check_animation(
        "webp lossy frames",
        &file,
        2,
        &[(first, 80), (green, 80), (last, 80)],
    );
}

#[test]
fn unknown_chunks_between_frames() {
    // 2.7.1.6: "Readers SHOULD ignore these chunks."
    let [red, blue] = [RED, BLUE].map(|color| Rgba::filled(3, 3, color));
    let file = animation(
        3,
        3,
        0,
        &[
            frame(0, 0, 90, 0, &red),
            frame(0, 0, 90, 0, &blue),
            chunk(b"EXIF", &[1; 11]),
            chunk(b"what", &[1; 5]),
        ],
    );
    check_animation(
        "webp chunks after frames",
        &file,
        0,
        &[(red, 90), (blue, 90)],
    );
}

#[test]
fn reserved_frame_bits_are_ignored() {
    let [red, blue] = [RED, BLUE].map(|color| Rgba::filled(3, 3, color));
    let file = animation(
        3,
        3,
        0,
        &[frame(0, 0, 90, 0xfc, &red), frame(0, 0, 90, 0xfc, &blue)],
    );
    check_animation(
        "webp reserved frame bits",
        &file,
        0,
        &[(red, 90), (blue, 90)],
    );
}

#[test]
fn a_frame_outside_the_canvas() {
    // 2.7.2: "VP8X.canvasWidth >= frame_right MUST be TRUE", and so for the
    // height. The first frame like this makes the file invalid; a later one
    // ends the animation, keeping what came before.
    let small = Rgba::filled(4, 4, RED);
    check_refused(
        "webp frame too far right",
        &animation(5, 4, 0, &[frame(2, 0, 50, 0, &small)]),
    );
    check_refused(
        "webp frame too far down",
        &animation(4, 5, 0, &[frame(0, 2, 50, 0, &small)]),
    );
    let file = animation(
        4,
        4,
        0,
        &[
            frame(0, 0, 50, 0, &small),
            frame(0, 0, 50, 0, &small),
            frame(2, 0, 50, 0, &small),
        ],
    );
    let picture = decode("webp later frame outside", &file);
    assert_eq!(picture.frames.len(), 2);
}

#[test]
fn a_damaged_later_frame_keeps_the_earlier_ones() {
    let frames = [RED, GREEN, BLUE].map(|color| Rgba::filled(4, 4, color));
    let mut broken = plain_lossless(&frames[2]);
    broken[0] = 0; // the signature byte
    let file = animation(
        4,
        4,
        0,
        &[
            frame(0, 0, 50, 0, &frames[0]),
            frame(0, 0, 60, 0, &frames[1]),
            anmf(0, 0, 4, 4, 70, 0, &[chunk(b"VP8L", &broken)]),
            frame(0, 0, 80, 0, &frames[0]),
        ],
    );
    let picture = decode("webp damaged frame", &file);
    assert_eq!(picture.frames.len(), 2);
    assert_image(
        "webp damaged frame, frame 0",
        &picture.frames[0].image,
        &frames[0],
        0,
    );
    assert_image(
        "webp damaged frame, frame 1",
        &picture.frames[1].image,
        &frames[1],
        0,
    );
}

#[test]
fn too_many_pixels_in_all_give_the_first_frame() {
    let [red, blue] = [RED, BLUE].map(|color| Rgba::filled(10, 10, color));
    let file = animation(
        10,
        10,
        5,
        &[frame(0, 0, 50, 0, &red), frame(0, 0, 50, 0, &blue)],
    );
    let whole = decode_picture(&file, 200).unwrap();
    assert_eq!(
        (whole.frames.len(), whole.loops),
        (2, 5),
        "exactly max_pixels fits"
    );
    let first = decode_picture(&file, 199).unwrap();
    assert_eq!((first.frames.len(), first.loops), (1, 0));
    assert_image("webp first frame only", first.image(), &red, 0);
    assert!(
        decode_picture(&file, 99).is_err(),
        "one frame alone is more than max_pixels"
    );
}

#[test]
fn an_animation_from_libwebp() {
    // The frames are stacked in one picture; see generate.py.
    let strip = expected("animated_lossless.png");
    let frames: Vec<_> = (0..6)
        .map(|index| {
            (
                Rgba::from_fn(56, 40, |x, y| strip.at(x, y + index * 40)),
                40 + u64::from(index) * 10,
            )
        })
        .collect();
    check_animation(
        "webp from libwebp",
        &data("animated_lossless.webp"),
        3,
        &frames,
    );
}
