//! The filters that hide the edges of blocks, and the enlarging of halved
//! colour channels.

use super::header::Filters;
use super::plane::{Plane, mirror};

/// Smooths each pixel with its eight neighbours, undoing the sharpening the
/// encoder did.
pub(super) fn gaborish(plane: &mut Plane, [near, far]: [f32; 2]) {
    let (width, height) = (plane.width, plane.height);
    let scale = 1.0 / (1.0 + 4.0 * (near + far));
    let (center, near, far) = (scale, near * scale, far * scale);
    // The rows above, at, and below, as they were.
    let mut rows = [Vec::new(), Vec::new(), Vec::new()];
    plane.padded_row(-1, 1, &mut rows[1]);
    plane.padded_row(0, 1, &mut rows[2]);
    for y in 0..height {
        rows.rotate_left(1);
        plane.padded_row(y as isize + 1, 1, &mut rows[2]);
        let [above, row, below] = &rows;
        let (above, row, below) = (&above[..width + 2], &row[..width + 2], &below[..width + 2]);
        for (x, out) in plane.row_mut(y).iter_mut().enumerate() {
            let sides = above[x + 1] + below[x + 1] + row[x] + row[x + 2];
            let corners = above[x] + above[x + 2] + below[x] + below[x + 2];
            *out = row[x + 1] * center + sides * near + corners * far;
        }
    }
}

/// How far the edge-preserving filter looks.
const MARGIN: usize = 3;

/// What the edge-preserving filter needs to know of each 8×8 block: how
/// strong it is there.
pub(super) enum Sigma<'a> {
    Everywhere(f32),
    /// One for each block, `width` in a row.
    Blocks {
        values: &'a [f32],
        width: usize,
    },
}

/// Averages each pixel with others nearby whose surroundings look alike.
pub(super) fn preserve_edges(planes: &mut [Plane; 3], filters: &Filters, sigma: &Sigma<'_>) {
    // The pixels compared, as steps (x, y), and around each those that count
    // for how alike two are.
    const PLUS: [(isize, isize); 4] = [(0, -1), (0, 1), (-1, 0), (1, 0)];
    const DIAMOND: [(isize, isize); 12] = [
        (0, -2),
        (-1, -1),
        (0, -1),
        (1, -1),
        (-2, 0),
        (-1, 0),
        (1, 0),
        (2, 0),
        (-1, 1),
        (0, 1),
        (1, 1),
        (0, 2),
    ];
    if filters.edge_steps == 3 {
        edge_step(planes, filters, sigma, &DIAMOND, true, filters.first_scale);
    }
    edge_step(planes, filters, sigma, &PLUS, true, 1.0);
    if filters.edge_steps >= 2 {
        edge_step(planes, filters, sigma, &PLUS, false, filters.last_scale);
    }
}

/// The least sigma that filters at all.
const MIN_SIGMA: f32 = 0.3;

fn edge_step(
    planes: &mut [Plane; 3],
    filters: &Filters,
    sigma: &Sigma<'_>,
    steps: &[(isize, isize)],
    // Whether the four neighbours of both pixels are compared too.
    around: bool,
    scale: f32,
) {
    let (width, height) = (planes[0].width, planes[0].height);
    let padded = width + 2 * MARGIN;
    // Seven rows of each channel, as they were: row `y` is in slot `y % 8`.
    let mut kept: [Vec<Vec<f32>>; 3] = std::array::from_fn(|_| vec![vec![0.0; padded]; 8]);
    let slot = |y: isize| y.rem_euclid(8) as usize;
    let load = |kept: &mut [Vec<Vec<f32>>; 3], planes: &[Plane; 3], y: isize| {
        for (rows, plane) in kept.iter_mut().zip(planes) {
            if y >= height as isize && y >= MARGIN as isize {
                // The rows at the end have been filtered by now, but are
                // still kept as they were.
                let same = rows[mirror(y, height) % 8].clone();
                rows[slot(y)] = same;
            } else {
                plane.padded_row(y, MARGIN, &mut rows[slot(y)]);
            }
        }
    };
    for y in -(MARGIN as isize)..MARGIN as isize {
        load(&mut kept, planes, y);
    }
    // For each step, how much the pixels of a row and one either side of it
    // differ from those a step away. One more value at both ends.
    let mut differences = vec![[(); 3].map(|()| vec![0f32; width + 2]); steps.len()];
    let differ =
        |kept: &[Vec<Vec<f32>>; 3], y: isize, (dx, dy): (isize, isize), out: &mut [f32]| {
            out.fill(0.0);
            for (rows, scale) in kept.iter().zip(filters.channel_scale) {
                let here = &rows[slot(y)][MARGIN - 1..][..width + 2];
                let there = MARGIN.wrapping_add_signed(dx) - 1;
                let there = &rows[slot(y + dy)][there..][..width + 2];
                for ((out, a), b) in out.iter_mut().zip(here).zip(there) {
                    *out += (a - b).abs() * scale;
                }
            }
        };
    if around {
        for (rows, &step) in differences.iter_mut().zip(steps) {
            differ(&kept, -1, step, &mut rows[1]);
            differ(&kept, 0, step, &mut rows[2]);
        }
    }
    let mut strength = vec![0f32; width];
    let mut weights = vec![0f32; width];
    let mut sums = [(); 3].map(|()| vec![0f32; width]);
    let mut distances = vec![0f32; width];
    for y in 0..height {
        let at = y as isize;
        load(&mut kept, planes, at + MARGIN as isize);
        for (rows, &step) in differences.iter_mut().zip(steps) {
            if around {
                rows.rotate_left(1);
                differ(&kept, at + 1, step, &mut rows[2]);
            } else {
                differ(&kept, at, step, &mut rows[1]);
            }
        }
        if !fill_strength(&mut strength, sigma, y, scale, filters.border_scale) {
            continue;
        }
        weights.fill(1.0);
        for (sum, rows) in sums.iter_mut().zip(&kept) {
            sum.copy_from_slice(&rows[slot(at)][MARGIN..][..width]);
        }
        for (rows, &(dx, dy)) in differences.iter().zip(steps) {
            let [above, row, below] = rows;
            let row = &row[..width + 2];
            if around {
                let (above, below) = (&above[1..][..width], &below[1..][..width]);
                for (x, distance) in distances.iter_mut().enumerate() {
                    *distance = row[x] + row[x + 1] + row[x + 2] + above[x] + below[x];
                }
            } else {
                distances.copy_from_slice(&row[1..=width]);
            }
            for ((distance, strength), weight) in
                distances.iter_mut().zip(&strength).zip(&mut weights)
            {
                *distance = (1.0 + *distance * strength).max(0.0);
                *weight += *distance;
            }
            for (sum, rows) in sums.iter_mut().zip(&kept) {
                let there = &rows[slot(at + dy)][MARGIN.wrapping_add_signed(dx)..][..width];
                for ((sum, value), weight) in sum.iter_mut().zip(there).zip(&distances) {
                    *sum += value * weight;
                }
            }
        }
        for (plane, sum) in planes.iter_mut().zip(&sums) {
            for ((out, sum), weight) in plane.row_mut(y).iter_mut().zip(sum).zip(&weights) {
                *out = sum / weight;
            }
        }
    }
}

/// How fast weights fall as pixels differ, for each pixel of row `y`: a
/// negative number. False if the row needs no filtering at all.
fn fill_strength(
    strength: &mut [f32],
    sigma: &Sigma<'_>,
    y: usize,
    scale: f32,
    border_scale: f32,
) -> bool {
    /// So that only equal pixels count.
    const NOTHING: f32 = -1e30;
    let base = 6.6 * (std::f32::consts::FRAC_1_SQRT_2 - 1.0) * scale;
    let border_row = matches!(y % 8, 0 | 7);
    let mut any = false;
    for (block, strength) in strength.chunks_mut(8).enumerate() {
        let sigma = match sigma {
            Sigma::Everywhere(sigma) => *sigma,
            Sigma::Blocks { values, width } => values[y / 8 * width + block],
        };
        if sigma < MIN_SIGMA {
            strength.fill(NOTHING);
            continue;
        }
        any = true;
        let inside = base / sigma;
        let border = inside * border_scale;
        strength.fill(if border_row { border } else { inside });
        strength[0] = border;
        if let Some(last) = strength.get_mut(7) {
            *last = border;
        }
    }
    any
}

/// Doubles the columns of a halved channel, `width` in all.
pub(super) fn double_columns(plane: &Plane, width: usize) -> Plane {
    let mut out = Plane::new(width, plane.height);
    for y in 0..plane.height {
        let row = plane.row(y);
        for (x, pair) in out.row_mut(y).chunks_mut(2).enumerate() {
            let near = row[x] * 0.75;
            pair[0] = near + row[x.saturating_sub(1)] * 0.25;
            if let Some(second) = pair.get_mut(1) {
                *second = near + row[(x + 1).min(row.len() - 1)] * 0.25;
            }
        }
    }
    out
}

/// Doubles the rows of a halved channel, `height` in all.
pub(super) fn double_rows(plane: &Plane, height: usize) -> Plane {
    let mut out = Plane::new(plane.width, height);
    for y in 0..height {
        let near = plane.row(y / 2);
        let far = if y % 2 == 0 {
            (y / 2).saturating_sub(1)
        } else {
            (y / 2 + 1).min(plane.height - 1)
        };
        for ((out, near), far) in out.row_mut(y).iter_mut().zip(near).zip(plane.row(far)) {
            *out = near * 0.75 + far * 0.25;
        }
    }
    out
}
