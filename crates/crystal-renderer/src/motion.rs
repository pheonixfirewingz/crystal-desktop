//! Crystal Desktop's motion curve, shared by the compositor and the apps so
//! window and app motion cannot drift apart.

/// Crystal Desktop's single motion curve, `cubic-bezier(0.2, 0.8, 0.2, 1)`,
/// at normalized time `t` (`0.0..=1.0`).
pub fn ease_out(t: f32) -> f32 {
    bezier(0.2, 0.8, 0.2, 1.0, t)
}

/// Evaluates CSS `cubic-bezier(x1, y1, x2, y2)` at normalized time `t` (`0.0..=1.0`).
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    bezier(
        f64::from(x1),
        f64::from(y1),
        f64::from(x2),
        f64::from(y2),
        t,
    )
}

fn bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let target_x = f64::from(t);

    let sample_x = |u: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u
    };
    let sample_dx = |u: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)
    };
    let sample_y = |u: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
    };

    // Newton-Raphson with bracketed bisection fallback.
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    let mut u = target_x;
    for _ in 0..8 {
        let err = sample_x(u) - target_x;
        if err.abs() < 1e-7 {
            return sample_y(u) as f32;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let dx = sample_dx(u);
        if dx.abs() < 1e-6 {
            break;
        }
        let next = u - err / dx;
        u = if next > lo && next < hi {
            next
        } else {
            0.5 * (lo + hi)
        };
    }
    for _ in 0..24 {
        let err = sample_x(u) - target_x;
        if err.abs() < 1e-7 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u) as f32
}

#[cfg(test)]
mod tests {
    use super::{cubic_bezier, ease_out};

    #[test]
    fn ease_out_is_the_spec_curve() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        let mut last = 0.0;
        for i in 0..=100 {
            let t = i as f32 / 100.0;
            let y = ease_out(t);
            assert!(y >= last, "not monotonic at {t}");
            assert!((y - cubic_bezier(0.2, 0.8, 0.2, 1.0, t)).abs() < 1e-6);
            last = y;
        }
        // Linear control points give the identity.
        assert!((cubic_bezier(0.0, 0.0, 1.0, 1.0, 0.3) - 0.3).abs() < 1e-5);
    }
}
