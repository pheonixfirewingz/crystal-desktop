#version 450
#include "common.glsl"
void main() {
    vec2 corner = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1);
    vec2 position = pc.rect.xy + corner * pc.rect.zw;
    gl_Position = vec4(position / pc.viewport.xy * 2.0 - 1.0, 0.0, 1.0);
}
