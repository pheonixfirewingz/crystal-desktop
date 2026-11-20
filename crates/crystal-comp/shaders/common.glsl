// Shared by every Crystal compositor shader. One push-constant block (128
// bytes); each draw is a four-vertex strip covering `rect`.
layout(push_constant) uniform Push {
    vec4 rect;      // quad: x, y, width, height in target pixels
    vec4 viewport;  // target width, height
    vec4 color;     // premultiplied RGBA
    vec4 radii;     // corner radii: top-left, top-right, bottom-right, bottom-left
    vec4 shape;     // rounded shape the coverage is measured against
    vec4 params;    // shader-specific
    vec4 extra;     // shader-specific
    vec4 extra2;    // shader-specific
} pc;
