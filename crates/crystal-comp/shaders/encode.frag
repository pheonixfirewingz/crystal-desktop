#version 450
// The composed frame to the scan-out image, when it is not composed there
// directly: HDR, the magnifier, or a colour filter.
// params.x: SDR white in cd/m² for a BT.2100 PQ signal from extended
// gamma 2.2 (see color.glsl), 0 for SDR. params.y: colour filter, 0 off, 1 matrix,
// 2 matrix then inversion. params.z: enlargement, 1 none. params.w: width
// of the lens frame inside rect, 0 none.
// extra.rgb: Night Light Bradford LMS gains (HDR). extra.a: the lens
// frame's colour, 0xRRGGBB. extra2.xy: scene position shown at the output's
// origin. color, radii, shape: the filter's rows.
// Colour-managed surfaces were already fitted to the display's peak when
// they were composed.
#include "common.glsl"
#include "color.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;

vec3 scene(vec2 pixel) {
    if (pc.params.z <= 1.0) {
        return texelFetch(source, ivec2(pixel), 0).rgb;
    }
    vec2 local = pixel - pc.rect.xy;
    vec2 edge = min(local, pc.rect.zw - local);
    if (min(edge.x, edge.y) < pc.params.w) {
        int rgb = int(pc.extra.a);
        return vec3((rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255) / 255.0;
    }
    vec2 at = pc.extra2.xy + pixel / pc.params.z;
    return texture(source, at / pc.viewport.xy).rgb;
}

void main() {
    vec3 c = scene(gl_FragCoord.xy);
    int filtered = int(pc.params.y);
    if (filtered != 0) {
        c = vec3(dot(pc.color.rgb, c), dot(pc.radii.rgb, c), dot(pc.shape.rgb, c));
        c = filtered == 2 ? 1.0 - clamp(c, 0.0, 1.0) : max(c, 0.0);
    }
    if (pc.params.x > 0.0) {
        vec3 linear = gamma22_decode(c);
        vec3 bt2020 = max(linear * BT709_TO_BT2020, 0.0);
        if (pc.extra.rgb != vec3(1.0)) {
            bt2020 = max(((bt2020 * BT2020_TO_LMS) * pc.extra.rgb) * LMS_TO_BT2020, 0.0);
        }
        c = pq_encode(bt2020 * pc.params.x);
    }
    result = vec4(c, 1.0);
}
