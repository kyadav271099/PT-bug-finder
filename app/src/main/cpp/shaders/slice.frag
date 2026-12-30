#version 450

layout(push_constant) uniform Push {
    vec2 viewport_size;
    vec2 pre_col0;
    vec2 pre_col1;
    float time_sec;
    float density;
} pc;

layout(location = 0) in vec4 vColor;
layout(location = 1) in vec2 vLocalPx;
layout(location = 2) in vec2 vSizePx;
layout(location = 3) flat in uint vFlags;
layout(location = 4) in float vRadius;
layout(location = 5) in float vBorder;

layout(location = 0) out vec4 outColor;

float roundedBoxSdf(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    bool isJank = (vFlags & 1u) != 0u;
    bool isError = (vFlags & 2u) != 0u;
    bool isSelected = (vFlags & 4u) != 0u;
    bool isCoalesced = (vFlags & 8u) != 0u;
    bool isFlame = (vFlags & 16u) != 0u;
    bool isInstant = (vFlags & 32u) != 0u;

    vec2 halfSize = max(vSizePx * 0.5, vec2(0.5));
    vec2 p = vLocalPx - halfSize;

    float alpha = vColor.a;
    vec3 rgb = vColor.rgb;

    if (isInstant) {
        // Diamond marker for zero-duration instant events.
        float d = abs(p.x) / halfSize.x + abs(p.y) / halfSize.y;
        float edge = fwidth(d);
        alpha *= 1.0 - smoothstep(1.0 - edge, 1.0 + edge, d);
    } else if (vRadius > 0.0) {
        float r = min(vRadius, min(halfSize.x, halfSize.y));
        float dist = roundedBoxSdf(p, halfSize, r);
        float aa = max(fwidth(dist), 0.5);
        alpha *= 1.0 - smoothstep(-aa, aa, dist);
        if (isSelected && vBorder > 0.0 && dist > -vBorder) {
            rgb = mix(rgb, vec3(1.0, 1.0, 1.0), 0.85);
            alpha = 1.0;
        }
    }

    // Subtle top-to-bottom shading for visual depth on slice/flamegraph bars.
    if (isFlame || vSizePx.y >= 16.0) {
        float grad = mix(1.08, 0.90, clamp(vLocalPx.y / max(vSizePx.y, 1.0), 0.0, 1.0));
        rgb *= grad;
    }

    // Diagonal hazard stripe for jank (amber) or error (crimson) slices.
    if (isJank || isError) {
        float stripe = mod(vLocalPx.x + vLocalPx.y, 10.0 * max(pc.density, 1.0));
        if (stripe < 3.0 * max(pc.density, 1.0)) {
            vec3 stripeCol = isError ? vec3(1.0, 0.25, 0.25) : vec3(1.0, 0.78, 0.2);
            rgb = mix(rgb, stripeCol, 0.45);
        }
    }

    // Highlight coalesced dense micro-slice clusters slightly brighter.
    if (isCoalesced) {
        rgb = mix(rgb, vec3(0.95, 0.98, 1.0), 0.2);
    }

    if (alpha <= 0.004) {
        discard;
    }
    outColor = vec4(rgb, alpha);
}
