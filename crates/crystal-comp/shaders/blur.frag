#version 450
// One box-blur pass of half-width params.y along x (params.z = 0) or y,
// over the top-left extra.xy of the source (it may be a larger scratch).
#include "common.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;
void main() {
    int radius = int(pc.params.y);
    ivec2 step = pc.params.z < 0.5 ? ivec2(1, 0) : ivec2(0, 1);
    ivec2 size = ivec2(pc.extra.xy);
    ivec2 at = ivec2(gl_FragCoord.xy);
    vec4 sum = vec4(0.0);
    for (int i = -radius; i <= radius; i++) {
        sum += texelFetch(source, clamp(at + step * i, ivec2(0), size - 1), 0);
    }
    result = sum / float(2 * radius + 1);
}
