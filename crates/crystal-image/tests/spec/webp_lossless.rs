//! WebP lossless, RFC 9649 section 3. The section numbers below are the RFC's.

use crate::common::*;
use crate::vp8l_writer::*;

/// Encodes with the transforms that `transform` applies, then checks that the
/// decoder gives `image` back.
#[track_caller]
fn round_trip(name: &str, image: &Rgba, transform: impl FnOnce(&mut Lossless, &mut Vec<u32>)) {
    let mut lossless = Lossless::new(image.width, image.height);
    let mut pixels = argb_pixels(image);
    transform(&mut lossless, &mut pixels);
    check_still(name, &lossless_file(&lossless.finish(&pixels)), image);
}

/// Neighbouring pixels are alike but every channel moves: this keeps the
/// clamping and selecting predictors in all their branches.
fn wavy(width: u32, height: u32, seed: u64) -> Rgba {
    let mut random = Random::new(seed);
    Rgba::from_fn(width, height, |x, y| {
        let mut part = |phase: u32| {
            let wave = ((x * 23 + phase * 40) % 256).abs_diff(128)
                + ((y * 31 + phase * 90) % 256).abs_diff(128);
            (wave + random.below(24)).min(255) as u8
        };
        [part(0), part(1), part(2), part(3)]
    })
}

#[test]
fn sizes_without_transforms() {
    // 3.4: sizes are stored minus one.
    for (width, height) in [(1, 1), (2, 1), (1, 2), (3, 7), (64, 2), (257, 1), (1, 300)] {
        round_trip(
            &format!("vp8l {width}x{height}"),
            &noise(width, height, 1),
            |_, _| {},
        );
    }
}

#[test]
fn widest_picture() {
    // 3.4: 14 bits give at most 16384.
    let image = Rgba::from_fn(16384, 2, |x, y| [(x >> 6) as u8, y as u8, 7, 255]);
    round_trip("vp8l widest", &image, |_, _| {});
}

#[test]
fn alpha_hint_does_not_change_decoding() {
    // 3.4: alpha_is_used "is a hint only and SHOULD NOT impact decoding".
    let image = noise(9, 5, 2);
    let payload = Lossless::with_header(9, 5, 0, 0).finish(&argb_pixels(&image));
    check_still("vp8l alpha hint off", &lossless_file(&payload), &image);
}

#[test]
fn nonzero_version_is_an_error() {
    // 3.4: "Any other value MUST be treated as an error."
    for version in 1..8 {
        let payload = Lossless::with_header(1, 1, 0, version).finish(&[0xff12_3456]);
        check_refused("vp8l version", &lossless_file(&payload));
    }
}

#[test]
fn wrong_signature_is_an_error() {
    let mut payload = plain_lossless(&noise(2, 2, 3));
    payload[0] = 0x2e;
    check_refused("vp8l signature", &lossless_file(&payload));
}

#[test]
fn prefix_code_descriptions() {
    // 3.7.2.1: one, two, or many symbols a channel, in every way to write them.
    let one = Rgba::filled(6, 5, [17, 200, 3, 129]);
    let two = Rgba::from_fn(6, 5, |x, y| {
        if (x * y) % 3 == 1 {
            [1, 90, 250, 0]
        } else {
            [0, 91, 3, 255]
        }
    });
    let few = Rgba::from_fn(20, 9, |x, y| {
        [(x * x) as u8, (x + y) as u8, y as u8, 255 - (x / 6) as u8]
    });
    let many = noise(61, 43, 4);
    let styles = [
        ("usual", Codes::Usual),
        ("swapped", Codes::SimpleSwapped),
        ("plain", Codes::Plain),
        ("counted", Codes::Counted),
        ("runs", Codes::Runs),
    ];
    for (style_name, style) in styles {
        for (image_name, image) in [("one", &one), ("two", &two), ("few", &few), ("many", &many)] {
            let payload = Lossless::new(image.width, image.height)
                .codes(style)
                .finish(&argb_pixels(image));
            check_still(
                &format!("vp8l codes {style_name} {image_name}"),
                &lossless_file(&payload),
                image,
            );
        }
    }
}

#[test]
fn long_prefix_codes() {
    // 3.7.2.1.2: code lengths go up to 15. Counts that grow like the
    // Fibonacci numbers give a green code that deep.
    let mut counts = vec![1u32, 1];
    while counts.len() < 16 {
        counts.push(counts[counts.len() - 1] + counts[counts.len() - 2]);
    }
    let mut greens: Vec<u8> = counts
        .iter()
        .enumerate()
        .flat_map(|(value, &n)| vec![value as u8 * 11; n as usize])
        .collect();
    let mut random = Random::new(6);
    for at in (1..greens.len()).rev() {
        greens.swap(at, random.below(at as u32 + 1) as usize);
    }
    let height = greens.len() as u32 / 17;
    let image = Rgba::from_fn(17, height, |x, y| {
        [0, greens[(y * 17 + x) as usize], 0, 255]
    });
    round_trip("vp8l long codes", &image, |_, _| {});
}

#[test]
fn repeat_code_before_any_length() {
    // 3.7.2.1.2: "If code 16 is used before a nonzero value has been emitted,
    // a value of 8 is repeated." 256 lengths of 8 start with such a code.
    let mut out = Lossless::new(2, 1);
    out.out.put(0, 3); // no transform, no colour cache, one code group
    let mut greens = vec![8; 256];
    greens.extend([0; 24]);
    write_normal_code(&mut out.out, &greens, Codes::Runs);
    for symbol in [5, 6, 255] {
        out.out.put(1, 1); // simple code, one 8-bit symbol: red, blue, alpha
        out.out.put(0, 1);
        out.out.put(1, 1);
        out.out.put(symbol, 8);
    }
    out.out.put(0b0001, 4); // distance: simple, one symbol, one bit wide, 0
    // Canonical 8-bit codes for 0..255 are the values, most significant first.
    for green in [0b1100_0101u8, 0b0000_0010] {
        out.out.put(u32::from(green.reverse_bits()), 8);
    }
    let want = Rgba::new(2, 1, vec![[5, 0b1100_0101, 6, 255], [5, 2, 6, 255]]);
    check_still(
        "vp8l repeat first",
        &lossless_file(&out.out.finish()),
        &want,
    );
}

/// A picture whose green code has the given lengths and no pixel data worth
/// the name, to see whether the code itself is refused.
fn file_with_green_lengths(lengths: &[u32]) -> Vec<u8> {
    let mut out = Lossless::new(4, 4);
    out.out.put(0, 3);
    let mut all = lengths.to_vec();
    all.resize(280, 0);
    write_normal_code(&mut out.out, &all, Codes::Runs);
    for _ in 0..4 {
        out.out.put(0b0001, 4);
    }
    out.out.put(0, 32);
    out.out.put(0, 32);
    lossless_file(&out.out.finish())
}

#[test]
fn incomplete_and_oversubscribed_codes_are_errors() {
    // 3.7.2.1: "The described tree must be a complete binary tree."
    check_still(
        "vp8l complete code",
        &file_with_green_lengths(&[1, 2, 2]),
        &Rgba::filled(4, 4, [0, 0, 0, 0]),
    );
    check_refused("vp8l incomplete code", &file_with_green_lengths(&[2, 2, 2]));
    check_refused("vp8l incomplete pair", &file_with_green_lengths(&[1, 2]));
    check_refused(
        "vp8l oversubscribed code",
        &file_with_green_lengths(&[1, 1, 1]),
    );
}

#[test]
fn max_symbol_beyond_the_alphabet_is_an_error() {
    // 3.7.2.1.2: "If max_symbol is larger than the size of the alphabet for
    // the symbol type, the bitstream is invalid."
    let mut out = Lossless::new(1, 1);
    out.out.put(0, 3);
    out.out.put(0, 1); // normal code
    out.out.put(0, 4); // four code length code lengths: 17, 18, 0, 1
    for length in [0, 0, 1, 1] {
        out.out.put(length, 3);
    }
    out.out.put(1, 1);
    out.out.put(4, 3); // max_symbol has 10 bits
    out.out.put(281 - 2, 10); // green has 280 symbols
    out.out.put(1, 1); // length 1 for symbol 0, then zeros
    for _ in 0..40 {
        out.out.put(0, 32);
    }
    check_refused("vp8l max_symbol", &lossless_file(&out.out.finish()));
}

#[test]
fn every_predictor_mode() {
    // 3.5.1, table 2. The width is odd and the blocks do not divide it.
    for mode in 0..14 {
        for (kind, image) in [("noise", noise(19, 14, 10)), ("wavy", wavy(19, 14, 11))] {
            round_trip(
                &format!("vp8l predictor {mode} {kind}"),
                &image,
                |out, pixels| {
                    out.predictor(pixels, 2, |_, _| mode);
                },
            );
        }
    }
}

#[test]
fn predictors_on_narrow_pictures() {
    // 3.5.1: the left column uses T, the top row L, and the rightmost column
    // takes the row's own first pixel for TR, whatever the mode.
    for mode in 0..14 {
        for (width, height) in [(1, 9), (2, 9), (9, 1), (3, 3)] {
            let image = wavy(width, height, 12);
            round_trip(
                &format!("vp8l predictor {mode} {width}x{height}"),
                &image,
                |out, pixels| {
                    out.predictor(pixels, 2, |_, _| mode);
                },
            );
        }
    }
}

#[test]
fn predictor_block_sizes() {
    // 3.5.1: size_bits = ReadBits(3) + 2, so blocks of 4 to 512.
    let image = wavy(150, 70, 13);
    for size_bits in 2..=9 {
        round_trip(
            &format!("vp8l predictor blocks {size_bits}"),
            &image,
            |out, pixels| {
                out.predictor(pixels, size_bits, |x, y| (x * 5 + y * 3 + 11) % 14);
            },
        );
    }
}

#[test]
fn top_right_of_the_last_column_by_hand() {
    // 3.5.1 worked out by hand, not through the test's own encoder logic:
    // 2x2, mode 3 (TR), residuals chosen so that each pixel is easy to follow.
    //   (0,0) = 0xff000000 + 00102030 = ff102030
    //   (1,0) = L          + 00010101 = ff112131
    //   (0,1) = T (0,0)    + 00404040 = ff506070
    //   (1,1) = TR, which is (0,1)     = ff506070, + 00000001 = ff506071
    let mut out = Lossless::new(2, 2);
    out.predictor(&mut [0; 4], 2, |_, _| 3);
    let payload = out.finish(&[0x0010_2030, 0x0001_0101, 0x0040_4040, 0x0000_0001]);
    let want = Rgba::new(
        2,
        2,
        [0xff10_2030, 0xff11_2131, 0xff50_6070, 0xff50_6071]
            .map(from_argb)
            .to_vec(),
    );
    check_still("vp8l top right by hand", &lossless_file(&payload), &want);
}

#[test]
fn color_transform() {
    // 3.5.2: signed 3.5 fixed point elements; blue uses the restored red.
    let image = noise(21, 18, 14);
    for (at, element) in [
        [0, 0, 0],
        [32, 0, 0],
        [0, 32, 0],
        [0, 0, 32],
        [-128, 127, -1],
        [127, -128, 127],
        [-7, 90, -128],
    ]
    .into_iter()
    .enumerate()
    {
        round_trip(&format!("vp8l color {at}"), &image, |out, pixels| {
            out.color(pixels, 2, |_, _| element)
        });
    }
    for size_bits in 2..=9 {
        round_trip(
            &format!("vp8l color blocks {size_bits}"),
            &image,
            |out, pixels| {
                out.color(pixels, size_bits, |x, y| {
                    [
                        (x * 37 + 5) as u8 as i8,
                        (y * 71) as u8 as i8,
                        (x * y * 13 + 99) as u8 as i8,
                    ]
                });
            },
        );
    }
}

#[test]
fn subtract_green() {
    // 3.5.3
    round_trip("vp8l subtract green", &noise(17, 9, 15), |out, pixels| {
        out.subtract_green(pixels)
    });
}

fn table(size: usize, seed: u64) -> Vec<u32> {
    let mut random = Random::new(seed);
    (0..size).map(|_| random.next()).collect()
}

#[test]
fn palettes_with_every_bundling() {
    // 3.5.4, table 3: 1-2 colours pack 8 pixels, 3-4 pack 4, 5-16 pack 2. The
    // widths leave every possible remainder in the last bundle.
    for size in [1, 2, 3, 4, 5, 9, 16, 17, 100, 256] {
        for width in [1, 2, 3, 7, 8, 9, 16, 21] {
            let colors = table(size, size as u64);
            let mut random = Random::new(16 + u64::from(width));
            let indices: Vec<u8> = (0..width * 5)
                .map(|_| random.below(size as u32) as u8)
                .collect();
            let image = Rgba::new(
                width,
                5,
                indices
                    .iter()
                    .map(|&index| from_argb(colors[usize::from(index)]))
                    .collect(),
            );
            let mut out = Lossless::new(width, 5);
            let bundled = out.palette(&colors, &indices);
            let payload = out.finish(&bundled);
            check_still(
                &format!("vp8l palette {size} width {width}"),
                &lossless_file(&payload),
                &image,
            );
        }
    }
}

#[test]
fn palette_index_beyond_the_table_is_transparent() {
    // 3.5.4: "If the index is equal to or larger than color_table_size, the
    // argb color value should be set to 0x00000000 (transparent black)."
    for (size, beyond) in [
        (3, 3),
        (5, 5),
        (5, 15),
        (16, 0),
        (17, 17),
        (17, 255),
        (200, 201),
    ] {
        let colors: Vec<u32> = table(size, 17)
            .iter()
            .map(|color| color | 0xff00_0000)
            .collect();
        let indices = [0u8, beyond, 1, beyond, 2, 2, beyond];
        let pixel = |&index: &u8| {
            colors
                .get(usize::from(index))
                .map_or([0; 4], |&color| from_argb(color))
        };
        let image = Rgba::new(7, 1, indices.iter().map(pixel).collect());
        let mut out = Lossless::new(7, 1);
        let bundled = out.palette(&colors, &indices);
        let payload = out.finish(&bundled);
        check_still(
            &format!("vp8l palette {size} index {beyond}"),
            &lossless_file(&payload),
            &image,
        );
    }
}

#[test]
fn transforms_combined_in_any_order() {
    // 3.5: the inverse transforms run last one first, and each comes at most
    // once. The palette is left for the next test.
    let image = wavy(37, 22, 18);
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        round_trip(
            &format!("vp8l transforms {order:?}"),
            &image,
            |out, pixels| {
                for transform in order {
                    match transform {
                        0 => out.predictor(pixels, 3, |x, y| (x + y * 5 + 1) % 14),
                        1 => out.color(pixels, 4, |x, y| {
                            [(x * 50) as u8 as i8, -30, (y * 60) as u8 as i8]
                        }),
                        _ => out.subtract_green(pixels),
                    }
                }
            },
        );
    }
}

#[test]
fn transforms_after_a_palette_use_the_bundled_width() {
    // 3.5.4: "image_width is subsampled by width_bits. This affects the size
    // of subsequent transforms."
    for size in [2, 4, 16, 40] {
        let colors = table(size, 19);
        let mut random = Random::new(20);
        let indices: Vec<u8> = (0..83 * 21)
            .map(|_| random.below(size as u32) as u8)
            .collect();
        let image = Rgba::new(
            83,
            21,
            indices
                .iter()
                .map(|&index| from_argb(colors[usize::from(index)]))
                .collect(),
        );
        let mut out = Lossless::new(83, 21);
        let mut pixels = out.palette(&colors, &indices);
        out.predictor(&mut pixels, 2, |x, y| (x * 3 + y) % 14);
        out.color(&mut pixels, 3, |x, _| [9, (x * 20) as u8 as i8, -100]);
        out.subtract_green(&mut pixels);
        let payload = out.finish(&pixels);
        check_still(
            &format!("vp8l palette {size} and all transforms"),
            &lossless_file(&payload),
            &image,
        );
    }
}

#[test]
fn palette_after_another_transform() {
    // The order is free (3.8.2): here the residuals of a predictor are indexed.
    let mut random = Random::new(21);
    let residuals = table(12, 22);
    let indices: Vec<u8> = (0..30 * 11).map(|_| random.below(12) as u8).collect();
    // Build the picture that has exactly these residuals under mode 1 (L);
    // the left column is predicted from T, the first pixel from black.
    let mut pixels: Vec<u32> = Vec::new();
    for (at, &index) in indices.iter().enumerate() {
        let predicted = match (at % 30, at / 30) {
            (0, 0) => 0xff00_0000,
            (0, _) => pixels[at - 30],
            _ => pixels[at - 1],
        };
        let (p, r) = (
            predicted.to_be_bytes(),
            residuals[usize::from(index)].to_be_bytes(),
        );
        pixels.push(u32::from_be_bytes(std::array::from_fn(|c| {
            p[c].wrapping_add(r[c])
        })));
    }
    let image = Rgba::new(
        30,
        11,
        pixels.iter().map(|&pixel| from_argb(pixel)).collect(),
    );
    let mut out = Lossless::new(30, 11);
    out.predictor(&mut pixels, 5, |_, _| 1);
    let bundled = out.palette(&residuals, &indices);
    let payload = out.finish(&bundled);
    check_still(
        "vp8l palette after predictor",
        &lossless_file(&payload),
        &image,
    );
}

#[test]
fn a_transform_used_twice_is_an_error() {
    // 3.5: "Each transform is allowed to be used only once."
    let mut out = Lossless::new(3, 3);
    let mut pixels = argb_pixels(&noise(3, 3, 23));
    out.subtract_green(&mut pixels);
    out.subtract_green(&mut pixels);
    check_refused(
        "vp8l subtract green twice",
        &lossless_file(&out.finish(&pixels)),
    );
}

#[test]
fn color_cache_of_every_size() {
    // 3.6.2.3: 1 to 11 bits; every pixel enters the cache.
    let colors = table(40, 24);
    let mut random = Random::new(25);
    let image = Rgba::from_fn(31, 17, |_, _| {
        // Half from a small set, half new, with opaque black among them.
        from_argb(if random.below(2) == 0 {
            colors[random.below(40) as usize]
        } else {
            random.next()
        })
    });
    for bits in 1..=11 {
        let mut cache = ColorCache::new(bits);
        let tokens: Vec<Token> = argb_pixels(&image)
            .into_iter()
            .map(|pixel| cache.token(pixel))
            .collect();
        assert!(tokens.iter().any(|token| matches!(token, Token::Cache(_))));
        for codes in [Codes::Usual, Codes::Plain] {
            let payload = Lossless::new(31, 17)
                .codes(codes)
                .pixels(&tokens, bits, None);
            check_still(
                &format!("vp8l cache {bits} bits"),
                &lossless_file(&payload),
                &image,
            );
        }
    }
}

#[test]
fn color_cache_starts_out_transparent_black() {
    // 3.6.2.3: "all entries in all color cache values are set to zero".
    let tokens = [
        Token::Cache(3),
        Token::Literal(0xff01_0203),
        Token::Cache(9),
    ];
    let payload = Lossless::new(3, 1).pixels(&tokens, 4, None);
    let want = Rgba::new(3, 1, vec![[0; 4], [1, 2, 3, 255], [0; 4]]);
    check_still("vp8l cache starts empty", &lossless_file(&payload), &want);
}

#[test]
fn copied_pixels_enter_the_color_cache() {
    // 3.6.2.3: "inserting every pixel, be it produced by backward referencing
    // or as literals, into the cache in the order they appear".
    // Find two colours that share a slot: a, b; copying a again must evict b.
    let cache = ColorCache::new(2);
    let a = 0xff10_2030;
    let b = (1..)
        .map(|step| a + step)
        .find(|&color| cache.index(color) == cache.index(a))
        .unwrap();
    let slot = cache.index(a);
    let tokens = [
        Token::Literal(a),
        Token::Literal(b),
        Token::Copy {
            length: 1,
            distance_code: 122,
        }, // two pixels back: a
        Token::Cache(slot),
    ];
    let payload = Lossless::new(4, 1).pixels(&tokens, 2, None);
    let want = Rgba::new(4, 1, [a, b, a, a].map(from_argb).to_vec());
    check_still(
        "vp8l copies fill the cache",
        &lossless_file(&payload),
        &want,
    );
}

#[test]
fn color_cache_size_out_of_range_is_an_error() {
    // 3.6.2.3: "The range of allowed values for color_cache_code_bits is
    // [1..11]. Compliant decoders MUST indicate a corrupted bitstream".
    for bits in [0, 12, 13, 14, 15] {
        let mut out = Lossless::new(2, 2);
        out.out.put(0, 1); // no transform
        out.out.put(1, 1);
        out.out.put(bits, 4);
        for _ in 0..64 {
            out.out.put(0, 32);
        }
        check_refused(
            &format!("vp8l cache of {bits} bits"),
            &lossless_file(&out.out.finish()),
        );
    }
}

/// Runs the tokens with the RFC's rules in the plainest way.
fn play(width: u32, tokens: &[Token]) -> Vec<u32> {
    let mut pixels = Vec::new();
    for token in tokens {
        match *token {
            Token::Literal(pixel) => pixels.push(pixel),
            Token::Copy {
                length,
                distance_code,
            } => {
                let distance = match distance_code {
                    1..=120 => {
                        let (xi, yi) = DISTANCE_MAP[distance_code as usize - 1];
                        (xi + yi * width as i32).max(1) as usize
                    }
                    _ => distance_code as usize - 120,
                };
                for _ in 0..length {
                    pixels.push(pixels[pixels.len() - distance]);
                }
            }
            Token::Cache(_) => unreachable!("not used with caches"),
        }
    }
    pixels
}

#[track_caller]
fn check_tokens(name: &str, width: u32, tokens: &[Token]) {
    let pixels = play(width, tokens);
    let height = pixels.len() as u32 / width;
    let image = Rgba::new(width, height, pixels.into_iter().map(from_argb).collect());
    let payload = Lossless::new(width, height).pixels(tokens, 0, None);
    check_still(name, &lossless_file(&payload), &image);
}

#[test]
fn every_short_distance_code() {
    // 3.6.2.2.1, figure 20: 8 rows of noise, then each code used once, from
    // the middle of rows so that (xi, yi) is a plain offset.
    let width = 24;
    let mut random = Random::new(26);
    let mut tokens: Vec<Token> = (0..width * 8)
        .map(|_| Token::Literal(random.next()))
        .collect();
    let mut code = 0;
    while code < 120 {
        for x in 0..width {
            if (8..16).contains(&x) && code < 120 {
                code += 1;
                tokens.push(Token::Copy {
                    length: 1,
                    distance_code: code,
                });
            } else {
                tokens.push(Token::Literal(random.next()));
            }
        }
    }
    check_tokens("vp8l distance codes", width, &tokens);
}

#[test]
fn short_distance_codes_on_narrow_pictures() {
    // 3.6.2.2.1: dist = xi + yi * image_width, and "if (dist < 1) dist = 1".
    // With these widths many offsets wrap to other rows or fall below one.
    for width in [1, 2, 3, 5, 8] {
        let mut random = Random::new(27);
        let mut tokens: Vec<Token> = (0..width * 72)
            .map(|_| Token::Literal(random.next()))
            .collect();
        for distance_code in 1..=120 {
            tokens.push(Token::Copy {
                length: 1,
                distance_code,
            });
            tokens.extend((0..width - 1).map(|_| Token::Literal(random.next())));
        }
        check_tokens(
            &format!("vp8l distance codes, width {width}"),
            width,
            &tokens,
        );
    }
}

#[test]
fn backward_references() {
    // 3.6.2.2: overlapping copies, copies over several rows, every length
    // prefix code up to 4096, and distances up to the far end.
    let width = 131;
    let mut random = Random::new(28);
    let mut tokens: Vec<Token> = (0..300).map(|_| Token::Literal(random.next())).collect();
    let mut total = 300;
    let lengths = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 13, 16, 17, 24, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513,
        769,
    ];
    for (at, length) in lengths
        .into_iter()
        .chain([1025, 1537, 2049, 3073, 4095, 4096])
        .enumerate()
    {
        let distance = [1, 2, 3, 120, 121, 299, 130, 131, 132, total][at % 10].min(total);
        tokens.push(Token::Copy {
            length,
            distance_code: distance + 120,
        });
        tokens.push(Token::Literal(random.next()));
        total += length + 1;
    }
    let missing = total.next_multiple_of(width) - total;
    tokens.extend((0..missing).map(|_| Token::Literal(random.next())));
    check_tokens("vp8l backward references", width, &tokens);
}

#[test]
fn a_reference_before_the_first_pixel_is_no_panic() {
    let tokens = [
        Token::Literal(1),
        Token::Copy {
            length: 3,
            distance_code: 500,
        },
    ];
    check_survives(
        "vp8l far reference",
        &lossless_file(&Lossless::new(2, 2).pixels(&tokens, 0, None)),
    );
}

#[test]
fn a_reference_past_the_end_is_no_panic() {
    let tokens = [
        Token::Literal(1),
        Token::Copy {
            length: 4000,
            distance_code: 121,
        },
    ];
    check_survives(
        "vp8l long reference",
        &lossless_file(&Lossless::new(2, 2).pixels(&tokens, 0, None)),
    );
}

#[test]
fn meta_prefix_codes() {
    // 3.7.2.2: blocks choose their own code groups; blocks at the right and
    // bottom are cut off.
    let image = Rgba::from_fn(45, 38, |x, y| {
        let k = (x / 8 + y / 8 * 5) as u8;
        [
            k.wrapping_mul(7) ^ (x & 1) as u8,
            k.wrapping_mul(31) ^ (y & 3) as u8,
            k,
            255 - k,
        ]
    });
    let pixels = argb_pixels(&image);
    for prefix_bits in 2..=9 {
        let (columns, rows) = (
            45u32.div_ceil(1 << prefix_bits),
            38u32.div_ceil(1 << prefix_bits),
        );
        let groups = (0..columns * rows)
            .map(|block| (block * 7 + 3) % 5)
            .collect();
        let meta = Meta {
            prefix_bits,
            groups,
        };
        let payload = Lossless::new(45, 38).pixels(&literals(&pixels), 0, Some(&meta));
        check_still(
            &format!("vp8l meta codes {prefix_bits}"),
            &lossless_file(&payload),
            &image,
        );
    }
}

#[test]
fn unused_and_high_meta_prefix_codes() {
    // 3.7.2.2.2: the number of groups is the largest index plus one, used or
    // not, and the index has 16 bits: high byte in red, low byte in green.
    let image = noise(16, 8, 30);
    let meta = Meta {
        prefix_bits: 2,
        groups: vec![0, 299, 2, 299, 256, 1, 0, 43],
    };
    let payload = Lossless::new(16, 8).pixels(&literals(&argb_pixels(&image)), 0, Some(&meta));
    check_still("vp8l 300 code groups", &lossless_file(&payload), &image);
}

#[test]
fn references_across_code_groups() {
    // 3.7.2.3: the group is looked up at the position where a symbol starts,
    // also after a copy that ends in another block. The cache is shared.
    let mut random = Random::new(31);
    let mut cache = ColorCache::new(5);
    let mut pixels: Vec<u32> = Vec::new();
    let mut tokens = Vec::new();
    while pixels.len() < 40 * 30 {
        let room = 40 * 30 - pixels.len() as u32;
        if pixels.len() > 50 && random.below(4) == 0 {
            let length = (1 + random.below(30)).min(room);
            let distance = 1 + random.below(pixels.len() as u32 - 1);
            tokens.push(Token::Copy {
                length,
                distance_code: distance + 120,
            });
            for _ in 0..length {
                let pixel = pixels[pixels.len() - distance as usize];
                cache.token(pixel);
                pixels.push(pixel);
            }
        } else {
            let pixel = if random.below(2) == 0 {
                random.next()
            } else {
                0xff00_0000 | random.below(9)
            };
            tokens.push(cache.token(pixel));
            pixels.push(pixel);
        }
    }
    let image = Rgba::new(40, 30, pixels.into_iter().map(from_argb).collect());
    let meta = Meta {
        prefix_bits: 3,
        groups: (0..20).map(|block| block % 6).collect(),
    };
    let payload = Lossless::new(40, 30).pixels(&tokens, 5, Some(&meta));
    check_still(
        "vp8l references across groups",
        &lossless_file(&payload),
        &image,
    );
}

#[test]
fn everything_at_once() {
    // Transforms, a cache and code groups together; all sub-images use the
    // written-out code form.
    let image = wavy(66, 41, 32);
    let mut out = Lossless::new(66, 41).codes(Codes::Counted);
    let mut pixels = argb_pixels(&image);
    out.subtract_green(&mut pixels);
    out.predictor(&mut pixels, 4, |x, y| (x * 2 + y * 3) % 14);
    out.color(&mut pixels, 5, |x, y| [x as i8 * 11, 40, y as i8 * -31]);
    let mut cache = ColorCache::new(7);
    let tokens: Vec<Token> = pixels.iter().map(|&pixel| cache.token(pixel)).collect();
    let meta = Meta {
        prefix_bits: 4,
        groups: (0..15).map(|block| block % 4).collect(),
    };
    check_still(
        "vp8l everything",
        &lossless_file(&out.pixels(&tokens, 7, Some(&meta))),
        &image,
    );
}

#[test]
fn pictures_from_libwebp() {
    for name in [
        "lossless_scene",
        "lossless_fast",
        "lossless_smooth",
        "lossless_noise",
        "lossless_alpha",
        "lossless_2_colours",
        "lossless_4_colours",
        "lossless_16_colours",
        "lossless_100_colours",
    ] {
        check_still(
            name,
            &data(&format!("{name}.webp")),
            &expected(&format!("{name}.png")),
        );
    }
}
