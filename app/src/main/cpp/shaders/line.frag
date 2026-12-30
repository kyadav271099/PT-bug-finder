#version 450

layout(location = 0) in vec4 vColor;
layout(location = 1) flat in uint vFlags;

layout(location = 0) out vec4 outColor;

void main() {
    // flags bit 0 marks flow arrows slightly brighter for instant legibility.
    vec4 col = vColor;
    if ((vFlags & 1u) != 0u) {
        col.rgb = min(col.rgb * 1.15, vec3(1.0));
    }
    outColor = col;
}
