#version 450

struct LineVertex {
    float x;
    float y;
    uint color_abgr;
    uint flags;
    float reserved0;
    float reserved1;
};

layout(std430, set = 0, binding = 1) readonly buffer LineBuffer {
    LineVertex verts[];
} lineBuf;

layout(push_constant) uniform Push {
    vec2 viewport_size;
    vec2 pre_col0;
    vec2 pre_col1;
    float time_sec;
    float density;
} pc;

layout(location = 0) out vec4 vColor;
layout(location = 1) flat out uint vFlags;

void main() {
    LineVertex v = lineBuf.verts[gl_VertexIndex];
    vec2 ndc = (vec2(v.x, v.y) / max(pc.viewport_size, vec2(1.0))) * 2.0 - 1.0;
    mat2 preTransform = mat2(pc.pre_col0, pc.pre_col1);
    gl_Position = vec4(preTransform * ndc, 0.0, 1.0);
    vColor = unpackUnorm4x8(v.color_abgr);
    vFlags = v.flags;
}
