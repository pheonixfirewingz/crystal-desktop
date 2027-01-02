//! Reading attribute values: numbers, lengths, colours, and transforms.

use super::geometry::{Matrix, Rect};

/// Numbers separated by white space, commas, or nothing where that is
/// clear, as in path data.
pub(super) struct Numbers<'a> {
    rest: &'a str,
}

impl<'a> Numbers<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { rest: text }
    }

    fn skip(&mut self) {
        self.rest = self
            .rest
            .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
    }

    pub fn next(&mut self) -> Option<f64> {
        self.skip();
        let (number, rest) = number(self.rest)?;
        self.rest = rest;
        Some(number)
    }

    /// One of an arc's flags, which may stand without a separator.
    pub fn flag(&mut self) -> Option<bool> {
        self.skip();
        let (flag, rest) = match self.rest.as_bytes().first()? {
            b'0' => (false, &self.rest[1..]),
            b'1' => (true, &self.rest[1..]),
            _ => return None,
        };
        self.rest = rest;
        Some(flag)
    }

    /// The command letter that comes next, or `repeated` before a number;
    /// `None` at the end.
    pub fn letter_or(&mut self, repeated: Option<char>) -> Option<char> {
        self.skip();
        let next = self.rest.chars().next()?;
        if next.is_ascii_alphabetic() {
            self.rest = &self.rest[1..];
            return Some(next);
        }
        repeated
    }

    /// All numbers up to the end or the first thing that is not one.
    pub fn all(text: &str) -> Vec<f64> {
        let mut numbers = Numbers::new(text);
        std::iter::from_fn(|| numbers.next()).collect()
    }
}

/// The number `text` starts with, and what follows it.
fn number(text: &str) -> Option<(f64, &str)> {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        let rest = bytes.get(from..).unwrap_or_default();
        rest.iter().take_while(|byte| byte.is_ascii_digit()).count()
    };
    let mut end = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let whole = digits(end);
    end += whole;
    let mut fraction = 0;
    if bytes.get(end) == Some(&b'.') {
        fraction = digits(end + 1);
        if whole + fraction > 0 {
            end += 1 + fraction;
        }
    }
    if whole + fraction == 0 {
        return None;
    }
    // Not the start of `em` or `ex`.
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = digits(end + 1 + sign);
        if exponent > 0 {
            end += 1 + sign + exponent;
        }
    }
    let value: f64 = text[..end].parse().ok()?;
    Some((value.clamp(-1e30, 1e30), &text[end..]))
}

/// What a length is a multiple of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Unit {
    Px,
    /// Of the font size.
    Em,
    /// Of the viewport: hundredths.
    Percent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Length {
    pub value: f64,
    pub unit: Unit,
}

impl Length {
    pub const ZERO: Self = Self::px(0.0);

    pub const fn px(value: f64) -> Self {
        Self {
            value,
            unit: Unit::Px,
        }
    }

    pub const fn percent(value: f64) -> Self {
        Self {
            value,
            unit: Unit::Percent,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (value, unit) = number(text.trim())?;
        let (factor, unit) = match unit.trim().to_ascii_lowercase().as_str() {
            "" | "px" => (1.0, Unit::Px),
            "pt" => (4.0 / 3.0, Unit::Px),
            "pc" => (16.0, Unit::Px),
            "mm" => (96.0 / 25.4, Unit::Px),
            "cm" => (96.0 / 2.54, Unit::Px),
            "q" => (96.0 / 101.6, Unit::Px),
            "in" => (96.0, Unit::Px),
            "em" => (1.0, Unit::Em),
            "rem" => (16.0, Unit::Px),
            "ex" | "ch" => (0.5, Unit::Em),
            "%" => (1.0, Unit::Percent),
            _ => return None,
        };
        Some(Self {
            value: value * factor,
            unit,
        })
    }

    /// The length in pixels, where `whole` is what a percentage is of.
    pub fn resolve(self, font_size: f64, whole: f64) -> f64 {
        match self.unit {
            Unit::Px => self.value,
            Unit::Em => self.value * font_size,
            Unit::Percent => self.value * whole / 100.0,
        }
    }
}

/// An angle in degrees, which it is in if it does not say.
pub(super) fn angle(text: &str) -> Option<f64> {
    let (value, unit) = number(text.trim())?;
    Some(match unit.trim() {
        "" | "deg" => value,
        "rad" => value.to_degrees(),
        "grad" => value * 0.9,
        "turn" => value * 360.0,
        _ => return None,
    })
}

/// A number or a percentage, as a fraction.
pub(super) fn fraction(text: &str) -> Option<f64> {
    let (value, rest) = number(text.trim())?;
    match rest.trim() {
        "" => Some(value),
        "%" => Some(value / 100.0),
        _ => None,
    }
}

/// A straight colour with its alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Color {
    pub rgb: [u8; 3],
    pub alpha: f64,
}

impl Color {
    pub const BLACK: Self = Self {
        rgb: [0; 3],
        alpha: 1.0,
    };

    fn from_number(rgb: u32) -> Self {
        let [_, r, g, b] = rgb.to_be_bytes();
        Self {
            rgb: [r, g, b],
            alpha: 1.0,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(hex) = text.strip_prefix('#') {
            return Self::from_hex(hex);
        }
        let lower = text.to_ascii_lowercase();
        if let Some((name, arguments)) = lower.split_once('(') {
            return Self::from_function(name.trim(), arguments.trim_end_matches(')'));
        }
        if lower == "transparent" {
            return Some(Self {
                rgb: [0; 3],
                alpha: 0.0,
            });
        }
        let at = NAMES
            .binary_search_by(|(name, _)| (*name).cmp(&lower))
            .ok()?;
        Some(Self::from_number(NAMES[at].1))
    }

    fn from_hex(hex: &str) -> Option<Self> {
        let digits = hex
            .chars()
            .map(|c| c.to_digit(16))
            .collect::<Option<Vec<u32>>>()?;
        let bytes: Vec<u8> = match digits.len() {
            3 | 4 => digits.iter().map(|&digit| (digit * 17) as u8).collect(),
            6 | 8 => digits
                .chunks_exact(2)
                .map(|pair| (pair[0] * 16 + pair[1]) as u8)
                .collect(),
            _ => return None,
        };
        Some(Self {
            rgb: [bytes[0], bytes[1], bytes[2]],
            alpha: bytes.get(3).map_or(1.0, |&alpha| f64::from(alpha) / 255.0),
        })
    }

    fn from_function(name: &str, arguments: &str) -> Option<Self> {
        let parts: Vec<&str> = arguments
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() < 3 {
            return None;
        }
        let alpha = match parts.get(3) {
            Some(alpha) => fraction(alpha)?.clamp(0.0, 1.0),
            None => 1.0,
        };
        let byte = |value: f64| value.round().clamp(0.0, 255.0) as u8;
        let rgb = match name {
            "rgb" | "rgba" => {
                let channel = |part: &str| {
                    let value = fraction(part)?;
                    Some(byte(if part.ends_with('%') {
                        value * 255.0
                    } else {
                        value
                    }))
                };
                [channel(parts[0])?, channel(parts[1])?, channel(parts[2])?]
            }
            "hsl" | "hsla" => {
                let hue = angle(parts[0])?.rem_euclid(360.0) / 30.0;
                let percent = |part: &str| {
                    let value = number(part)?.0;
                    Some((value / 100.0).clamp(0.0, 1.0))
                };
                let (saturation, lightness) = (percent(parts[1])?, percent(parts[2])?);
                let reach = saturation * lightness.min(1.0 - lightness);
                [0.0, 8.0, 4.0].map(|offset: f64| {
                    let k = (offset + hue) % 12.0;
                    byte((lightness - reach * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)) * 255.0)
                })
            }
            _ => return None,
        };
        Some(Self { rgb, alpha })
    }
}

/// The transforms of a `transform` attribute, joined. `None` if it has an
/// error, which disables it.
pub(super) fn transform(text: &str) -> Option<Matrix> {
    transform_in(text, 16.0, (0.0, 0.0))
}

/// Like [`transform`], resolving percentage translations against `box_size`
/// and font-relative units against `font_size`.
pub(super) fn transform_in(text: &str, font_size: f64, box_size: (f64, f64)) -> Option<Matrix> {
    let mut matrix = Matrix::IDENTITY;
    let mut rest = text.trim();
    while !rest.is_empty() && rest != "none" {
        let (name, after) = rest.split_once('(')?;
        let (arguments, after) = after.split_once(')')?;
        rest = after.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        let name = name.trim();
        // CSS writes units where the attribute has plain numbers.
        let mut values = Vec::new();
        let parts = arguments.replace(',', " ");
        for part in parts.split_ascii_whitespace() {
            let (value, unit) = number(part)?;
            let whole = match (name, values.len()) {
                ("translate", 0) | ("translateX", 0) | ("rotate", 1) => box_size.0,
                ("translate", 1) | ("translateY", 0) | ("rotate", 2) => box_size.1,
                _ => 0.0,
            };
            match unit {
                "" | "deg" => values.push(value),
                "rad" => values.push(value.to_degrees()),
                "grad" => values.push(value * 0.9),
                "turn" => values.push(value * 360.0),
                unit if number(unit).is_some() => values.extend(Numbers::all(part)),
                _ => values.push(Length::parse(part)?.resolve(font_size, whole)),
            }
        }
        let next = match (name, values.as_slice()) {
            ("matrix", &[a, b, c, d, e, f]) => Matrix::new(a, b, c, d, e, f),
            ("translate", &[x]) => Matrix::translate(x, 0.0),
            ("translate", &[x, y]) => Matrix::translate(x, y),
            ("translateX", &[x]) => Matrix::translate(x, 0.0),
            ("translateY", &[y]) => Matrix::translate(0.0, y),
            ("scale", &[both]) => Matrix::scale(both, both),
            ("scale", &[x, y]) => Matrix::scale(x, y),
            ("scaleX", &[x]) => Matrix::scale(x, 1.0),
            ("scaleY", &[y]) => Matrix::scale(1.0, y),
            ("rotate", &[angle]) => Matrix::rotate(angle),
            ("rotate", &[angle, x, y]) => Matrix::translate(x, y)
                .then_inner(Matrix::rotate(angle))
                .then_inner(Matrix::translate(-x, -y)),
            ("skewX", &[angle]) | ("skew", &[angle]) => {
                Matrix::new(1.0, 0.0, angle.to_radians().tan(), 1.0, 0.0, 0.0)
            }
            ("skewY", &[angle]) => Matrix::new(1.0, angle.to_radians().tan(), 0.0, 1.0, 0.0, 0.0),
            ("skew", &[ax, ay]) => Matrix::new(
                1.0,
                ay.to_radians().tan(),
                ax.to_radians().tan(),
                1.0,
                0.0,
                0.0,
            ),
            _ => return None,
        };
        matrix = matrix.then_inner(next);
    }
    matrix.is_finite().then_some(matrix)
}

pub(super) fn view_box(text: &str) -> Option<Rect> {
    match Numbers::all(text).as_slice() {
        &[x, y, width, height] if width > 0.0 && height > 0.0 => {
            Some(Rect::new(x, y, width, height))
        }
        _ => None,
    }
}

/// How a view box is fitted (`preserveAspectRatio`): the matrix from it to
/// `viewport`, and whether what sticks out is cut off.
pub(super) fn fit(view: Rect, viewport: Rect, aspect: Option<&str>) -> (Matrix, bool) {
    let mut words = aspect
        .unwrap_or_default()
        .split_ascii_whitespace()
        .filter(|&word| word != "defer");
    let align = words.next().unwrap_or("xMidYMid");
    let slice = words.next() == Some("slice");
    let mut sx = viewport.width() / view.width();
    let mut sy = viewport.height() / view.height();
    if align != "none" {
        let both = if slice { sx.max(sy) } else { sx.min(sy) };
        (sx, sy) = (both, both);
    }
    let place = |low: &str, high: &str| {
        if align.contains(low) {
            0.0
        } else if align.contains(high) {
            1.0
        } else {
            0.5
        }
    };
    let (x, y) = if align == "none" {
        (0.0, 0.0)
    } else {
        (place("xMin", "xMax"), place("YMin", "YMax"))
    };
    let matrix = Matrix::new(
        sx,
        0.0,
        0.0,
        sy,
        viewport.x0 - view.x0 * sx + (viewport.width() - view.width() * sx) * x,
        viewport.y0 - view.y0 * sy + (viewport.height() - view.height() * sy) * y,
    );
    (matrix, slice)
}

/// The element a `url(#id)` names, and what follows it.
pub(super) fn url(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim().strip_prefix("url(")?;
    let (inside, after) = rest.split_once(')')?;
    let inside = inside.trim().trim_matches(['"', '\'']);
    Some((inside.strip_prefix('#')?, after.trim()))
}

/// SVG 1.1 section 4.4: the colour names, sorted.
const NAMES: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_colours_and_lengths() {
        assert_eq!(
            Numbers::all("1.5.5-2e1,+3 4em"),
            [1.5, 0.5, -20.0, 3.0, 4.0]
        );
        let color = |text: &str| Color::parse(text).map(|color| color.rgb);
        assert_eq!(color("#f80"), Some([255, 136, 0]));
        assert_eq!(color("rgb(100%, 50%, 0)"), Some([255, 128, 0]));
        assert_eq!(color("HSL(120, 100%, 25%)"), Some([0, 128, 0]));
        assert_eq!(color("RebeccaPurple"), Some([0x66, 0x33, 0x99]));
        assert_eq!(color("#12"), None);
        assert!(NAMES.is_sorted());
        assert_eq!(Length::parse("1in"), Some(Length::px(96.0)));
        assert_eq!(Length::parse("2em").unwrap().resolve(10.0, 0.0), 20.0);
    }

    #[test]
    fn transforms_apply_right_to_left() {
        let matrix = transform("translate(10 20) scale(2)").unwrap();
        assert_eq!(matrix.apply((1.0, 1.0)), (12.0, 22.0));
        assert!(transform("rotate(1 2)").is_none());
        let (matrix, _) = fit(
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(0.0, 0.0, 40.0, 20.0),
            None,
        );
        assert_eq!(matrix.apply((0.0, 0.0)), (10.0, 0.0));
    }
}
