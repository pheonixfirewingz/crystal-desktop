#version 450
// Box-averages factor×factor blocks (params.y: 2 or 4) of the source region
// at extra.xy, size extra.zw, into a small image. Whole blocks use bilinear
// taps; blocks cut by the region's edge average only the pixels inside it,
// like the software renderer, so nothing outside the region is read.
#include "common.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;
void main() {
    float factor = pc.params.y;
    vec2 offset = floor(gl_FragCoord.xy) * factor;
    vec2 block = pc.extra.xy + offset;
    if (all(lessThanEqual(offset + factor, pc.extra.zw))) {
        vec2 size = vec2(textureSize(source, 0));
        if (factor > 2.5) {
            result = 0.25 * (texture(source, (block + vec2(1.0, 1.0)) / size)
                + texture(source, (block + vec2(3.0, 1.0)) / size)
                + texture(source, (block + vec2(1.0, 3.0)) / size)
                + texture(source, (block + vec2(3.0, 3.0)) / size));
        } else {
            result = texture(source, (block + vec2(1.0)) / size);
        }
        return;
    }
    ivec2 count = ivec2(min(vec2(factor), pc.extra.zw - offset));
    vec4 sum = vec4(0.0);
    for (int y = 0; y < count.y; y++) {
        for (int x = 0; x < count.x; x++) {
            sum += texelFetch(source, ivec2(block) + ivec2(x, y), 0);
        }
    }
    result = sum / float(count.x * count.y);
}
