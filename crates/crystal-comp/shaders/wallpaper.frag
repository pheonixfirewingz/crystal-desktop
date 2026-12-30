#version 450
// Native GPU procedural wallpapers for Crystal's five built-in gradient
// presets (0 Aurora, 1 Midnight, 2 Dusk, 3 Ember, 4 Snow).
// Evaluated per physical output pixel in floating point so 10-bit PQ HDR
// displays get smooth, banding-free gradients at full native resolution
// with Display-P3 wide gamut and subtle HDR core radiance instead of a
// stretched 8-bit SDR buffer.
// params.x: preset index (0..=4).
// params.y: display HDR headroom (1.0 on SDR, peak_nits / sdr_white_nits on HDR).
#include "common.glsl"
#include "color.glsl"
layout(location = 0) out vec4 result;

float ign(vec2 p) {
    return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715)))) - 0.5;
}

float radial_weight(vec2 uv, vec2 center, vec2 radius) {
    vec2 d = (uv - center) / radius;
    float r = clamp(1.0 - length(d) / 0.72, 0.0, 1.0);
    return r * r * (3.0 - 2.0 * r);
}

void apply_radial(
    inout vec3 color,
    inout float glow,
    vec2 uv,
    vec2 center,
    vec2 radius,
    vec3 target,
    bool linear_space
) {
    float w = radial_weight(uv, center, radius);
    if (w > 0.0) {
        vec3 stop = linear_space ? gamma22_decode(target) : target;
        color = mix(color, stop, w);
        glow = max(glow, w * w);
    }
}

vec3 base_gradient(vec2 uv, float angle_deg, vec3 start, vec3 end, bool linear_space) {
    float rad = radians(angle_deg);
    float ux = sin(rad);
    float uy = -cos(rad);
    float span = max(abs(ux) + abs(uy), 1e-5);
    float t = clamp(((uv.x - 0.5) * ux + (uv.y - 0.5) * uy) / span + 0.5, 0.0, 1.0);
    vec3 a = linear_space ? gamma22_decode(start) : start;
    vec3 b = linear_space ? gamma22_decode(end) : end;
    return mix(a, b, t);
}

void main() {
    int preset = int(pc.params.x + 0.5);
    float headroom = max(pc.params.y, 1.0);
    bool hdr = headroom > 1.001;
    vec2 uv = (gl_FragCoord.xy - pc.rect.xy) / max(pc.rect.zw, vec2(1.0));
    float glow = 0.0;
    vec3 color;
    bool dark = false;

    if (preset == 1) {
        // Midnight
        dark = true;
        color = base_gradient(uv, 160.0, vec3(11.0, 15.0, 34.0) / 255.0, vec3(22.0, 12.0, 28.0) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.18, 0.92), vec2(0.55, 0.55), vec3(0x13, 0x6a, 0x62) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.78, 0.88), vec2(0.55, 0.60), vec3(0x9a, 0x4a, 0x1c) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.88, 0.12), vec2(0.50, 0.50), vec3(0x7a, 0x2a, 0x74) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.12, 0.18), vec2(0.60, 0.55), vec3(0x2b, 0x49, 0xb8) / 255.0, hdr);
    } else if (preset == 2) {
        // Dusk
        color = base_gradient(uv, 200.0, vec3(241.0, 231.0, 251.0) / 255.0, vec3(251.0, 233.0, 225.0) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.55, 0.55), vec2(0.50, 0.50), vec3(0xff, 0xd1, 0xe6) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.80, 0.25), vec2(0.60, 0.60), vec3(0xb4, 0x9b, 0xff) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.20, 0.80), vec2(0.70, 0.60), vec3(0xff, 0x9b, 0x7a) / 255.0, hdr);
    } else if (preset == 3) {
        // Ember
        dark = true;
        color = base_gradient(uv, 200.0, vec3(18.0, 13.0, 31.0) / 255.0, vec3(28.0, 15.0, 16.0) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.55, 0.55), vec2(0.50, 0.50), vec3(0x5a, 0x23, 0x46) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.80, 0.25), vec2(0.60, 0.60), vec3(0x43, 0x30, 0x8f) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.20, 0.80), vec2(0.70, 0.60), vec3(0x8c, 0x33, 0x24) / 255.0, hdr);
    } else if (preset == 4) {
        // Snow
        color = base_gradient(uv, 170.0, vec3(247.0, 249.0, 253.0) / 255.0, vec3(238.0, 242.0, 248.0) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.70, 0.90), vec2(0.60, 0.60), vec3(0xff, 0xf1, 0xdc) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.85, 0.20), vec2(0.55, 0.55), vec3(0xfd, 0xe6, 0xf1) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.20, 0.25), vec2(0.60, 0.50), vec3(0xdf, 0xe9, 0xff) / 255.0, hdr);
    } else {
        // Aurora
        color = base_gradient(uv, 160.0, vec3(231.0, 236.0, 250.0) / 255.0, vec3(244.0, 238.0, 246.0) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.18, 0.92), vec2(0.55, 0.55), vec3(0x92, 0xe3, 0xcf) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.78, 0.88), vec2(0.55, 0.60), vec3(0xff, 0xd2, 0x9a) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.88, 0.12), vec2(0.50, 0.50), vec3(0xf3, 0xa9, 0xd4) / 255.0, hdr);
        apply_radial(color, glow, uv, vec2(0.12, 0.18), vec2(0.60, 0.55), vec3(0x8a, 0xb4, 0xff) / 255.0, hdr);
    }

    if (hdr) {
        float h = clamp(headroom - 1.0, 0.0, 2.5);
        vec3 bt2020;
        if (dark) {
            // Deep velvety shadows stay dark while glowing cores lift smoothly
            // into HDR headroom with full Display-P3 chromatic richness.
            float boost = 1.0 + 1.25 * glow * min(h, 1.6);
            bt2020 = max((color * boost) * P3_TO_BT2020, 0.0);
        } else {
            // Bright presets stay comfortable near SDR white with airy P3
            // pastel richness and a gentle skylight highlight sheen.
            float p3_mix = 0.65 * min(h, 1.0);
            vec3 c709 = color * BT709_TO_BT2020;
            vec3 cp3 = color * P3_TO_BT2020;
            float boost = 1.0 + 0.12 * glow * min(h, 1.5);
            bt2020 = max(mix(c709, cp3, p3_mix) * boost, 0.0);
        }
        bt2020 = tone_map(bt2020, headroom, headroom);
        vec3 extended = gamma22_encode(bt2020 * BT2020_TO_BT709);
        result = vec4(extended, 1.0);
    } else {
        float dither = ign(gl_FragCoord.xy);
        result = vec4(clamp(color + vec3(dither / 255.0), 0.0, 1.0), 1.0);
    }
}
