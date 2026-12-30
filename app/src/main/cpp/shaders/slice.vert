#version 450

struct RectInstance {
    float x;
    float y;
    float w;
    float h;
    uint color_abgr;
    uint flags;
    float corner_radius;
    float border_width;
};

layout(std430, set = 0, binding = 0) readonly buffer RectBuffer {
    RectInstance items[];
} rectBuf;

layout(push_constant) uniform Push {
    vec2 viewport_size;
    vec2 pre_col0;
    vec2 pre_col1;
    float time_sec;
    float density;
} pc;

layout(location = 0) out vec4 vColor;
layout(location = 1) out vec2 vLocalPx;
layout(location = 2) out vec2 vSizePx;
layout(location = 3) flat out uint vFlags;
layout(location = 4) out float vRadius;
layout(location = 5) out float vBorder;

const vec2 kQuadCorners[6] = vec2[6](
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0)
);

void main() {
    RectInstance r = rectBuf.items[gl_InstanceIndex];
    vec2 uv = kQuadCorners[gl_VertexIndex];
    vec2 local_px = uv * vec2(r.w, r.h);
    vec2 screen_px = vec2(r.x, r.y) + local_px;

    vec2 ndc = (screen_px / max(pc.viewport_size, vec2(1.0))) * 2.0 - 1.0;
    mat2 preTransform = mat2(pc.pre_col0, pc.pre_col1);
    vec2 rotated = preTransform * ndc;

    gl_Position = vec4(rotated, 0.0, 1.0);
    vColor = unpackUnorm4x8(r.color_abgr);
    vLocalPx = local_px;
    vSizePx = vec2(r.w, r.h);
    vFlags = r.flags;
    vRadius = r.corner_radius;
    vBorder = r.border_width;
}
