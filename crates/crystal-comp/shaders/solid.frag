#version 450
// params.x: 0 rounded fill, 1 rounded border (params.y thickness),
// 2 drop shadow (params.y blur radius).
#include "common.glsl"
#include "sdf.glsl"
layout(location = 0) out vec4 result;
void main() {
    vec2 pixel = gl_FragCoord.xy;
    float amount;
    if (pc.params.x < 0.5) {
        amount = coverage(pixel, pc.shape, pc.radii);
    } else if (pc.params.x < 1.5) {
        float t = pc.params.y;
        vec4 inner = vec4(pc.shape.xy + t, pc.shape.zw - 2.0 * t);
        vec4 inner_radii = max(pc.radii - t, vec4(0.0));
        float outer = coverage(pixel, pc.shape, pc.radii);
        float hole = inner.z > 0.0 && inner.w > 0.0 ? coverage(pixel, inner, inner_radii) : 0.0;
        amount = max(outer - hole, 0.0);
    } else {
        float r = max(max(pc.radii.x, pc.radii.y), max(pc.radii.z, pc.radii.w));
        if (all(greaterThanEqual(pixel, pc.shape.xy + vec2(r)))
            && all(lessThanEqual(pixel, pc.shape.xy + pc.shape.zw - vec2(r)))) {
            amount = 1.0;  // inside the shape, away from its corners
        } else {
            float d = rounded_box(pixel, pc.shape, pc.radii);
            float blur = max(pc.params.y, 1.0);
            float remaining = clamp(1.0 - d / blur, 0.0, 1.0);
            amount = d <= 0.0 ? 1.0 : remaining * remaining;
        }
    }
    // Nothing to blend: skip the framebuffer read and write.
    if (amount == 0.0) {
        discard;
    }
    result = pc.color * amount;
}
