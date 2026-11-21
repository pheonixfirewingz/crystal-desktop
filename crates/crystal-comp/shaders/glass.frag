#version 450
// Frosted backdrop: the blurred image at binding 0 (origin extra2.xy, scale
// factor extra2.z), saturated by params.y, mixed in by the mask's coverage.
// params.x: 0 rounded mask (shape, radii); 1 alpha mask from the surface at
// binding 1 placed at extra.xy (premultiplied alpha above 0x50 is glass).
#include "common.glsl"
#include "sdf.glsl"
layout(set = 0, binding = 0) uniform sampler2D blurred;
layout(set = 0, binding = 1) uniform sampler2D mask;
layout(location = 0) out vec4 result;
void main() {
    vec2 pixel = gl_FragCoord.xy;
    float amount;
    if (pc.params.x < 0.5) {
        amount = coverage(pixel, pc.shape, pc.radii);
    } else {
        float alpha = texelFetch(mask, ivec2(pixel - pc.extra.xy), 0).a * 255.0;
        amount = clamp((alpha - 80.0) * 4.0 / 255.0, 0.0, 1.0);
    }
    if (amount == 0.0) {
        discard;
    }
    vec2 uv = (pixel - pc.extra2.xy) / pc.extra2.z / vec2(textureSize(blurred, 0));
    vec3 color = texture(blurred, uv).rgb;
    float luma = dot(color, vec3(77.0, 150.0, 29.0) / 256.0);
    color = clamp(vec3(luma) + (color - vec3(luma)) * pc.params.y, 0.0, 1.0);
    result = vec4(color * amount, amount);
}
