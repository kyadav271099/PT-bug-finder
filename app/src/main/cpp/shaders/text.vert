#version 450

struct GlyphInstance {
    float x;
    float y;
    float w;
    float h;
    float u0;
    float v0;
    float u1;
    float v1;
    uint color_abgr;
    uint reserved;
};

layout(std430, set = 0, binding = 2) readonly buffer GlyphBuffer {
    GlyphInstance items[];
} glyphBuf;

layout(push_constant) uniform Push {
    vec2 viewport_size;
    vec2 pre_col0;
    vec2 pre_col1;
    float time_sec;
    float density;
} pc;

layout(location = 0) out vec2 vUv;
layout(location = 1) out vec4 vColor;

const vec2 kQuadCorners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0)
);

void main() {
    GlyphInstance g = glyphBuf.items[gl_InstanceIndex];
    vec2 corner = kQuadCorners[gl_VertexIndex];
    vec2 screen_px = vec2(g.x, g.y) + corner * vec2(g.w, g.h);

    vec2 ndc = (screen_px / max(pc.viewport_size, vec2(1.0))) * 2.0 - 1.0;
    mat2 preTransform = mat2(pc.pre_col0, pc.pre_col1);

    gl_Position = vec4(preTransform * ndc, 0.0, 1.0);
    vUv = mix(vec2(g.u0, g.v0), vec2(g.u1, g.v1), corner);
    vColor = unpackUnorm4x8(g.color_abgr);
}
