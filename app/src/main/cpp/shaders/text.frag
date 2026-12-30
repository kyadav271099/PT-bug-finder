#version 450

layout(set = 0, binding = 3) uniform sampler2D uFontAtlas;

layout(location = 0) in vec2 vUv;
layout(location = 1) in vec4 vColor;

layout(location = 0) out vec4 outColor;

void main() {
    float sdf = texture(uFontAtlas, vUv).r;
    float edge = max(fwidth(sdf), 0.06);
    float alpha = smoothstep(0.5 - edge, 0.5 + edge, sdf) * vColor.a;
    if (alpha <= 0.01) {
        discard;
    }
    outColor = vec4(vColor.rgb, alpha);
}
