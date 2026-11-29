#version 450
// HDR scan-out: the composed frame (extended sRGB, see color.glsl) to a
// BT.2100 PQ signal. params.x: SDR white in cd/m²; extra.rgb: Night Light
// gains in linear light. Colour-managed surfaces were already fitted to
// the display's peak when they were composed.
#include "common.glsl"
#include "color.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;
void main() {
    vec3 c = texelFetch(source, ivec2(gl_FragCoord.xy), 0).rgb;
    vec3 linear = srgb_decode(c) * pc.extra.rgb;
    vec3 nits = max(linear * BT709_TO_BT2020, 0.0) * pc.params.x;
    result = vec4(pq_encode(nits), 1.0);
}
