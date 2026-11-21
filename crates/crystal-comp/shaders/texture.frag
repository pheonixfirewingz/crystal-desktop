#version 450
// A client surface or a CPU-drawn patch. params.x flags: 1 opaque (ignore
// alpha), 2 swap red and blue, 4 scaled (sample the whole buffer across
// rect), 8 rounded (coverage against shape/radii). extra.xy: buffer size,
// extra.zw: where the shown window starts in the buffer.
// Outside the buffer the fallback `color` shows.
#include "common.glsl"
#include "sdf.glsl"
layout(set = 0, binding = 0) uniform sampler2D source;
layout(location = 0) out vec4 result;
void main() {
    int flags = int(pc.params.x);
    vec2 pixel = gl_FragCoord.xy;
    vec2 local = pixel - pc.rect.xy;
    vec4 texel;
    if ((flags & 4) != 0) {
        texel = texture(source, local / pc.rect.zw);
    } else if (local.x < pc.extra.x && local.y < pc.extra.y) {
        texel = texelFetch(source, ivec2(local + pc.extra.zw), 0);
    } else {
        texel = pc.color;
        flags &= ~3;
    }
    if ((flags & 2) != 0) {
        texel = texel.bgra;
    }
    if ((flags & 1) != 0) {
        texel.a = 1.0;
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
