//! Putting one picture on another: patches on a frame, and a frame on what
//! was shown before.

use super::features::{Mix, Mixing, Patch};
use super::header::{BlendMode, Blending, ExtraKind, ImageHeader};
use super::plane::Plane;
use super::{invalid, unsupported};
use std::io;
use std::rc::Rc;

/// Three colours, then the extra channels.
pub(super) type Canvas = Vec<Plane>;

/// Frames kept for later ones.
pub(super) type Saved = [Option<Rc<Canvas>>; 4];

impl From<&Blending> for Mixing {
    fn from(blending: &Blending) -> Self {
        Self {
            mode: match blending.mode {
                BlendMode::Replace => Mix::Replace,
                BlendMode::Add => Mix::Add,
                BlendMode::Blend => Mix::Blend { below: false },
                BlendMode::MultiplyAdd => Mix::MultiplyAdd { below: false },
                BlendMode::Multiply => Mix::Multiply,
            },
            alpha: blending.alpha,
            clamp: blending.clamp,
        }
    }
}

/// Part of a picture, and where it goes on another.
struct Area {
    from: (usize, usize),
    to: (usize, usize),
    width: usize,
    height: usize,
}

impl Area {
    /// The `size` big part of a picture from `from` on that lies on the other
    /// when put at `to`.
    fn new(
        from: (usize, usize),
        to: (i64, i64),
        size: (usize, usize),
        source: &Plane,
        target: &Plane,
    ) -> Self {
        // The start in both, and how much is left from there.
        let side = |from: usize, to: i64, size: usize, source: usize, target: usize| {
            let cut = to.min(0).unsigned_abs() as usize;
            let from_end = (from + size).min(source);
            let (from, to) = (from + cut, to.max(0) as usize);
            let length = from_end.saturating_sub(from).min(target.saturating_sub(to));
            (from, to, length)
        };
        let across = side(from.0, to.0, size.0, source.width, target.width);
        let down = side(from.1, to.1, size.1, source.height, target.height);
        Self {
            from: (across.0, down.0),
            to: (across.1, down.1),
            width: across.2,
            height: down.2,
        }
    }
}

/// Puts an area of `new` on `base`. `mixings`: for the colours, then each
/// extra channel. `premultiplied`: for each extra channel.
fn put(base: &mut Canvas, new: &Canvas, area: &Area, mixings: &[Mixing], premultiplied: &[bool]) {
    let width = area.width;
    if width == 0 {
        return;
    }
    let mut old: Vec<Vec<f32>> = vec![vec![0.0; width]; base.len()];
    for row in 0..area.height {
        for (old, plane) in old.iter_mut().zip(&*base) {
            old.copy_from_slice(&plane.row(area.to.1 + row)[area.to.0..][..width]);
        }
        let source = |c: usize| &new[c].row(area.from.1 + row)[area.from.0..][..width];
        for (c, plane) in base.iter_mut().enumerate() {
            let mixing = mixings[c.saturating_sub(2)];
            let out = &mut plane.row_mut(area.to.1 + row)[area.to.0..][..width];
            let (old_row, new_row) = (old[c].as_slice(), source(c));
            let limit = |value: f32| {
                if mixing.clamp {
                    value.clamp(0.0, 1.0)
                } else {
                    value
                }
            };
            let alpha = 3 + mixing.alpha;
            let mode = match mixing.mode {
                Mix::Blend { .. } if premultiplied.is_empty() => Mix::Replace,
                Mix::MultiplyAdd { .. } if premultiplied.is_empty() => Mix::Add,
                mode => mode,
            };
            let below = matches!(
                mode,
                Mix::Blend { below: true } | Mix::MultiplyAdd { below: true }
            );
            let (top, bottom) = if below {
                (old_row, new_row)
            } else {
                (new_row, old_row)
            };
            let pairs = out.iter_mut().zip(top.iter().zip(bottom));
            match mode {
                Mix::Nothing => {}
                Mix::Replace => out.copy_from_slice(new_row),
                Mix::Add => {
                    for (out, (top, bottom)) in pairs {
                        *out = top + bottom;
                    }
                }
                Mix::Multiply => {
                    for (out, (top, bottom)) in pairs {
                        *out = limit(*top) * bottom;
                    }
                }
                Mix::Blend { .. } if c == alpha => {
                    for (out, (top, bottom)) in pairs {
                        *out = bottom + limit(*top) * (1.0 - bottom);
                    }
                }
                Mix::MultiplyAdd { .. } if c == alpha => out.copy_from_slice(bottom),
                Mix::Blend { .. } | Mix::MultiplyAdd { .. } => {
                    let (old_alpha, new_alpha) = (old[alpha].as_slice(), source(alpha));
                    let (top_alpha, bottom_alpha) = if below {
                        (old_alpha, new_alpha)
                    } else {
                        (new_alpha, old_alpha)
                    };
                    let alphas = top_alpha.iter().zip(bottom_alpha);
                    let adds = matches!(mode, Mix::MultiplyAdd { .. });
                    let premultiplied = premultiplied[mixing.alpha];
                    for ((out, (top, bottom)), (alpha, under)) in pairs.zip(alphas) {
                        let alpha = limit(*alpha);
                        *out = if adds {
                            bottom + alpha * top
                        } else if premultiplied {
                            top + bottom * (1.0 - alpha)
                        } else {
                            let mixed = 1.0 - (1.0 - alpha) * (1.0 - under);
                            if mixed > 0.0 {
                                (alpha * top + under * bottom * (1.0 - alpha)) / mixed
                            } else {
                                0.0
                            }
                        };
                    }
                }
            }
        }
    }
}

fn premultiplied(image: &ImageHeader) -> Vec<bool> {
    let kinds = image.extras.iter().map(|extra| &extra.kind);
    kinds
        .map(|kind| {
            matches!(
                kind,
                ExtraKind::Alpha {
                    premultiplied: true
                }
            )
        })
        .collect()
}

pub(super) fn draw_patches(
    canvas: &mut Canvas,
    image: &ImageHeader,
    patches: &[Patch],
    saved: &Saved,
) -> io::Result<()> {
    let premultiplied = premultiplied(image);
    let mut work = 64 * canvas[0].data.len() as u64 + (1 << 26);
    for patch in patches {
        let source = saved[patch.source]
            .as_ref()
            .ok_or_else(|| invalid("a JPEG XL patch comes from nowhere"))?;
        for (x, y, mixings) in &patch.places {
            let area = Area::new(
                (patch.left, patch.top),
                (i64::from(*x), i64::from(*y)),
                (patch.width, patch.height),
                &source[0],
                &canvas[0],
            );
            work = work
                .checked_sub((area.width * area.height) as u64)
                .ok_or_else(|| unsupported("so many JPEG XL patches"))?;
            put(canvas, source, &area, mixings, &premultiplied);
        }
    }
    Ok(())
}

/// The whole picture after `frame` is put at `x`, `y` on what earlier frames
/// left, as `mixings` and `sources` say for the colours and each extra
/// channel.
pub(super) fn compose(
    image: &ImageHeader,
    frame: Canvas,
    (x, y): (i32, i32),
    blendings: &[Blending],
    saved: &Saved,
) -> Canvas {
    let (width, height) = (image.width as usize, image.height as usize);
    let replaces = |blending: &Blending| blending.mode == BlendMode::Replace;
    let same = (frame[0].width, frame[0].height) == (width, height);
    if (x, y) == (0, 0) && same && blendings.iter().all(replaces) {
        return frame;
    }
    let mut canvas: Canvas = (0..frame.len())
        .map(|c| match &saved[blendings[c.saturating_sub(2)].source] {
            None => Plane::new(width, height),
            Some(source) => {
                let source = &source[c];
                if (source.width, source.height) == (width, height) {
                    return source.clone();
                }
                let mut plane = Plane::new(width, height);
                let across = width.min(source.width);
                for y in 0..height.min(source.height) {
                    plane.row_mut(y)[..across].copy_from_slice(&source.row(y)[..across]);
                }
                plane
            }
        })
        .collect();
    let area = Area::new(
        (0, 0),
        (i64::from(x), i64::from(y)),
        (frame[0].width, frame[0].height),
        &frame[0],
        &canvas[0],
    );
    let mixings: Vec<Mixing> = blendings.iter().map(Mixing::from).collect();
    put(&mut canvas, &frame, &area, &mixings, &premultiplied(image));
    canvas
}
