#version 450
// A client surface or a CPU-drawn patch. params.x flags: 1 opaque (ignore
// alpha), 2 swap red and blue, 4 scaled (sample the whole buffer across
// rect), 8 rounded (coverage against shape/radii), 16 colour-managed (see
// below), 32 faded (multiply by params.w, wp_alpha_modifier_v1), 512 Nebula
// HDR wallpaper enhancement (params.z = headroom); a turned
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

vec4 nebula_hdr(vec4 texel, vec2 uv, bool swap_rb) {
    vec3 c = texel.rgb;
    // Edge-preserving 4-tap dark-cloud debanding: smooths 8-bit PNG steps in
    // dark nebula regions without softening crisp star pinpoints.
    float luma = dot(c, vec3(0.2126, 0.7152, 0.0722));
    if (luma < 0.12) {
        vec2 step_uv = 1.5 / max(vec2(textureSize(source, 0)), vec2(1.0));
        vec3 acc = c;
        float w = 1.0;
        vec2 offs[4] = vec2[4](
            vec2(step_uv.x, 0.0),
            vec2(-step_uv.x, 0.0),
            vec2(0.0, step_uv.y),
            vec2(0.0, -step_uv.y)
        );
        for (int i = 0; i < 4; ++i) {
            vec3 s = texture(source, clamp(uv + offs[i], vec2(0.0), vec2(1.0))).rgb;
            if (swap_rb) {
                s = s.bgr;
            }
            vec3 diff = abs(s - c);
            if (max(max(diff.r, diff.g), diff.b) < 0.045) {
                acc += s;
                w += 1.0;
            }
        }
        c = acc / w;
    }
    vec3 linear = gamma22_decode(c);
    float headroom = max(pc.params.z, 1.0);
    float h = clamp(headroom - 1.0, 0.0, 2.5);
    vec3 bt2020 = max(mix(linear * BT709_TO_BT2020, linear * P3_TO_BT2020, 0.70 * min(h, 1.0)), 0.0);
    float y = dot(bt2020, vec3(0.2627, 0.6780, 0.0593));
    float star = smoothstep(0.28, 0.92, y);
    bt2020 *= 1.0 + star * min(h, 1.6) * 0.95;
    bt2020 = tone_map(bt2020, headroom, headroom);
    vec3 encoded = gamma22_encode(bt2020 * BT2020_TO_BT709);
    return vec4(encoded, 1.0);
}

void main() {
    int flags = int(pc.params.x);
    vec2 pixel = gl_FragCoord.xy;
    vec2 local = pixel - pc.rect.xy;
    vec2 sample_uv = vec2(0.0);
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
        sample_uv = uv;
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
        sample_uv = (vec2(at) + 0.5) / max(vec2(size), vec2(1.0));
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
    } else if ((flags & 512) != 0) {
        texel = nebula_hdr(texel, sample_uv, (flags & 2) != 0);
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
