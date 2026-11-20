#version 450
// Box-averages factor×factor blocks (params.y: 2 or 4) of the source region
// starting at extra.xy into a small image, using bilinear taps.
#include "common.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;
void main() {
    float factor = pc.params.y;
    vec2 block = pc.extra.xy + floor(gl_FragCoord.xy) * factor;
    vec2 size = vec2(textureSize(source, 0));
    if (factor > 2.5) {
        result = 0.25 * (texture(source, (block + vec2(1.0, 1.0)) / size)
            + texture(source, (block + vec2(3.0, 1.0)) / size)
            + texture(source, (block + vec2(1.0, 3.0)) / size)
            + texture(source, (block + vec2(3.0, 3.0)) / size));
    } else {
        result = texture(source, (block + vec2(1.0)) / size);
    }
}
