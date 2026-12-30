#version 450
// A client surface or a CPU-drawn patch. params.x flags: 1 opaque (ignore
// alpha), 2 swap red and blue, 4 scaled (sample the whole buffer across
// rect), 8 rounded (coverage against shape/radii), 16 colour-managed (see
// below), 32 faded (multiply by params.w, wp_alpha_modifier_v1); a turned
// dma-buf (set_buffer_transform, y-inverted) is sampled through 256 swap
// x and y, then 128 mirror x and 64 mirror y across the buffer. extra.xy:
// the shown size, extra.zw: where the shown window starts, both in the
// turned buffer.
// Colour-managed surfaces (wp_color_management_v1 / frog_color_management_v1)
// are converted to the composition space (extended gamma 2.2, see color.glsl):
// extra2.x transfer function (0 sRGB/ext-sRGB, 1 PQ, 2 linear scaled by
// extra2.w, 3 gamma 2.2, 4 BT.1886, 5 HLG, 6 power curve with exponent
// extra2.w), extra2.y primaries (0 sRGB, 1 BT.2020, 2 Display P3, 3 DCI-P3,
// 4 Adobe RGB), extra2.z SDR white in cd/m², extra2.w transfer parameter,
// params.y the content's peak in SDR-white units, params.z the target's
// headroom above SDR white (1 on an SDR target).
// Outside the buffer the fallback `color` shows.
#include "common.glsl"
#include "sdf.glsl"
#include "color.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;

vec4 to_composition(vec4 texel) {
    if (texel.a <= 0.0) {
        return vec4(0.0);
    }
    vec3 c = clamp(texel.rgb / texel.a, vec3(-65000.0), vec3(65000.0));
    int tf = int(pc.extra2.x);
    float white = pc.extra2.z;
    vec3 linear;
    if (tf == 1) {
        linear = pq_decode(c) / white;
    } else if (tf == 2) {
        linear = c * pc.extra2.w;
    } else if (tf == 3) {
        linear = mix(vec3(0.0), pow(max(c, 1e-7), vec3(2.2)), greaterThan(c, vec3(0.0)));
    } else if (tf == 4) {
        linear = mix(vec3(0.0), pow(max(c, 1e-7), vec3(2.4)), greaterThan(c, vec3(0.0)));
    } else if (tf == 5) {
        linear = hlg_decode(c) / white;
    } else if (tf == 6) {
        vec3 a = abs(c);
        linear = sign(c) * mix(vec3(0.0), pow(max(a, 1e-7), vec3(pc.extra2.w)), greaterThan(a, vec3(0.0)));
    } else {
        linear = srgb_decode(c);
    }
    float headroom = pc.params.z;
    float peak = max(pc.params.y, 1.0);
    int primaries = int(pc.extra2.y);
    if (headroom > 1.0) {
        // Tone-map in BT.2020 (the display's signal gamut) so saturated
        // BT.2020 and P3 colours below peak are not crushed by out-of-BT.709
        // channel overshoot before conversion into extended sRGB.
        vec3 bt2020 = linear;
        if (primaries == 0) {
            bt2020 = linear * BT709_TO_BT2020;
        } else if (primaries == 2) {
            bt2020 = linear * P3_TO_BT2020;
        } else if (primaries == 3) {
            bt2020 = linear * DCI_P3_TO_BT2020;
        } else if (primaries == 4) {
            bt2020 = linear * ADOBE_RGB_TO_BT2020;
        }
        bt2020 = tone_map(max(bt2020, 0.0), peak, headroom);
        linear = bt2020 * BT2020_TO_BT709;
    } else {
        if (primaries == 1) {
            linear = linear * BT2020_TO_BT709;
        } else if (primaries == 2) {
            linear = linear * P3_TO_BT709;
        } else if (primaries == 3) {
            linear = linear * DCI_P3_TO_BT709;
        } else if (primaries == 4) {
            linear = linear * ADOBE_RGB_TO_BT709;
        }
        linear = clamp(tone_map(linear, peak, 1.0), 0.0, 1.0);
    }
    vec3 encoded = clamp(gamma22_encode(linear), vec3(-65000.0), vec3(65000.0));
    return vec4(encoded * texel.a, texel.a);
}

void main() {
    int flags = int(pc.params.x);
    vec2 pixel = gl_FragCoord.xy;
    vec2 local = pixel - pc.rect.xy;
    vec4 texel;
    if ((flags & 4) != 0) {
        vec2 tex_size = vec2(textureSize(source, 0));
        vec2 turned_size = (flags & 256) != 0 ? tex_size.yx : tex_size;
        vec2 shown = pc.extra.xy;
        vec2 origin = pc.extra.zw;
        vec2 pos = origin + (local / pc.rect.zw) * shown;
        // Clamp bilinear taps to the cropped source rectangle so padding
        // pixels outside wp_viewport.set_source never bleed in.
        vec2 lo = origin + min(vec2(0.5), shown * 0.5);
        vec2 hi = origin + max(shown - 0.5, shown * 0.5);
        vec2 uv = clamp(pos, lo, hi) / turned_size;
        if ((flags & 256) != 0) {
            uv = uv.yx;
        }
        if ((flags & 128) != 0) {
            uv.x = 1.0 - uv.x;
        }
        if ((flags & 64) != 0) {
            uv.y = 1.0 - uv.y;
        }
        texel = texture(source, uv);
    } else if (local.x < pc.extra.x && local.y < pc.extra.y) {
        ivec2 at = ivec2(local + pc.extra.zw);
        ivec2 size = textureSize(source, 0);
        if ((flags & 256) != 0) {
            at = at.yx;
        }
        if ((flags & 128) != 0) {
            at.x = size.x - 1 - at.x;
        }
        if ((flags & 64) != 0) {
            at.y = size.y - 1 - at.y;
        }
        texel = texelFetch(source, at, 0);
    } else {
        texel = pc.color;
        flags &= ~3;
    }
    // Guard half-float client buffers against NaN/Inf poisoning the FP16
    // composition target.
    texel = mix(texel, vec4(0.0), bvec4(isnan(texel)));
    texel.rgb = clamp(texel.rgb, vec3(-65000.0), vec3(65000.0));
    texel.a = clamp(texel.a, 0.0, 1.0);
    if ((flags & 2) != 0) {
        texel = texel.bgra;
    }
    if ((flags & 1) != 0) {
        texel.a = 1.0;
    }
    if ((flags & 16) != 0) {
        texel = to_composition(texel);
    }
    if ((flags & 32) != 0) {
        texel *= pc.params.w;
    }
    if ((flags & 8) != 0) {
        texel *= coverage(pixel, pc.shape, pc.radii);
    }
    // Transparent: blending would leave the target as it is.
    if (texel == vec4(0.0)) {
        discard;
    }
    result = texel;
}
