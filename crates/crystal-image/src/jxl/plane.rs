//! A channel of numbers while it is worked on.

#[derive(Clone, Default)]
pub(super) struct Plane {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) data: Vec<f32>,
}

impl Plane {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0.0; width * height],
        }
    }

    #[inline]
    pub(super) fn row(&self, y: usize) -> &[f32] {
        &self.data[y * self.width..][..self.width]
    }

    #[inline]
    pub(super) fn row_mut(&mut self, y: usize) -> &mut [f32] {
        &mut self.data[y * self.width..][..self.width]
    }

    /// Cuts off columns at the right and rows at the bottom.
    pub(super) fn crop(&mut self, width: usize, height: usize) {
        if width < self.width {
            for y in 1..height.min(self.height) {
                let start = y * self.width;
                self.data.copy_within(start..start + width, y * width);
            }
            self.width = width;
        }
        self.height = self.height.min(height);
        self.data.truncate(self.width * self.height);
    }

    /// Row `y` with `margin` more values on both sides. Rows and columns
    /// beyond an edge mirror those inside it.
    pub(super) fn padded_row(&self, y: isize, margin: usize, out: &mut Vec<f32>) {
        let row = self.row(mirror(y, self.height));
        out.clear();
        out.extend(
            (1..=margin)
                .rev()
                .map(|x| row[mirror(-(x as isize), self.width)]),
        );
        out.extend_from_slice(row);
        out.extend((0..margin).map(|x| row[mirror((self.width + x) as isize, self.width)]));
    }
}

/// The place inside `0..size` that `at` mirrors, with the edge between two
/// equal values.
pub(super) fn mirror(at: isize, size: usize) -> usize {
    let mut at = at;
    loop {
        if at < 0 {
            at = -at - 1;
        } else if at >= size as isize {
            at = 2 * size as isize - 1 - at;
        } else {
            return at as usize;
        }
    }
}
