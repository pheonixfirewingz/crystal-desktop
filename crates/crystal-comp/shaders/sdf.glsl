// Signed distance to a rounded rectangle with per-corner radii (y down).
float rounded_box(vec2 p, vec4 shape, vec4 radii) {
    vec2 half_size = shape.zw * 0.5;
    vec2 q = p - (shape.xy + half_size);
    float r = q.x > 0.0 ? (q.y > 0.0 ? radii.z : radii.y) : (q.y > 0.0 ? radii.w : radii.x);
    r = min(r, min(half_size.x, half_size.y));
    vec2 d = abs(q) - half_size + r;
    return min(max(d.x, d.y), 0.0) + length(max(d, 0.0)) - r;
}

// Coverage from four sub-pixel samples, like the software renderer.
float coverage(vec2 pixel, vec4 shape, vec4 radii) {
    vec2 base = floor(pixel);
    // Away from the corners and edges every sample is inside: skip the
    // distance math (most of a window's pixels).
    float r = max(max(radii.x, radii.y), max(radii.z, radii.w));
    vec2 low = shape.xy + vec2(r);
    vec2 high = shape.xy + shape.zw - vec2(r);
    if (all(greaterThanEqual(base, low)) && all(lessThanEqual(base + 1.0, high))) {
        return 1.0;
    }
    // Wholly outside the shape's bounds: no sample is inside.
    if (any(lessThan(base + 1.0, shape.xy)) || any(greaterThan(base, shape.xy + shape.zw))) {
        return 0.0;
    }
    float covered = 0.0;
    covered += rounded_box(base + vec2(0.25, 0.25), shape, radii) <= 0.0 ? 1.0 : 0.0;
    covered += rounded_box(base + vec2(0.75, 0.25), shape, radii) <= 0.0 ? 1.0 : 0.0;
    covered += rounded_box(base + vec2(0.25, 0.75), shape, radii) <= 0.0 ? 1.0 : 0.0;
    covered += rounded_box(base + vec2(0.75, 0.75), shape, radii) <= 0.0 ? 1.0 : 0.0;
    return covered * 0.25;
}
