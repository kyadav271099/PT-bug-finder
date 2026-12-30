#ifndef PTBUGFINDER_SIMD_CULLER_HPP
#define PTBUGFINDER_SIMD_CULLER_HPP

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <vector>

#if defined(__aarch64__) || defined(__ARM_NEON)
#define PTBF_HAS_NEON 1
#include <arm_neon.h>
#else
#define PTBF_HAS_NEON 0
#endif

namespace ptbf::cull {

/// GPU instance record written straight into the persistently mapped Vulkan slice SSBO.
/// 32 bytes, std430-friendly, matching `shaders/slice.vert`.
struct GpuRectInstance {
    float x;          // Screen-space left (px)
    float y;          // Screen-space top (px)
    float w;          // Screen-space width (px)
    float h;          // Screen-space height (px)
    std::uint32_t color_abgr; // Packed 0xAABBGGRR
    std::uint32_t flags;      // bit 0: jank stripe, bit 1: error stripe, bit 2: selected, bit 3: coalesced, bit 4: flame, bit 5: instant diamond
    float corner_radius;
    float border_width;
};

static_assert(sizeof(GpuRectInstance) == 32, "GpuRectInstance must be 32 bytes");

/// Input interval mapped to screen pixels prior to SIMD culling & coalescing.
struct IntervalSoA {
    std::vector<float> x0;
    std::vector<float> x1;
    std::vector<std::uint32_t> source_index;
    std::size_t size() const noexcept { return x0.size(); }
    void clear() noexcept {
        x0.clear();
        x1.clear();
        source_index.clear();
    }
    void reserve(std::size_t n) {
        x0.reserve(n);
        x1.reserve(n);
        source_index.reserve(n);
    }
};

struct CullStats {
    std::uint32_t input_count = 0;
    std::uint32_t visible_count = 0;
    std::uint32_t coalesced_count = 0;
};

/// 4-wide ARM64 NEON viewport frustum culling (with exact C++20 scalar fallback on x86_64).
/// Appends indices of intervals intersecting `[clip_left, clip_right]` into `out_visible`.
inline std::uint32_t cull_intervals_x(
    const float* x0,
    const float* x1,
    std::size_t count,
    float clip_left,
    float clip_right,
    std::vector<std::uint32_t>& out_visible
) {
    out_visible.clear();
    if (count == 0 || x0 == nullptr || x1 == nullptr) {
        return 0;
    }
    out_visible.reserve(std::min<std::size_t>(count, 65536));

    std::size_t i = 0;
#if PTBF_HAS_NEON
    const float32x4_t v_left = vdupq_n_f32(clip_left);
    const float32x4_t v_right = vdupq_n_f32(clip_right);
    for (; i + 4 <= count; i += 4) {
        const float32x4_t vx0 = vld1q_f32(x0 + i);
        const float32x4_t vx1 = vld1q_f32(x1 + i);
        // Visible iff x1 >= clip_left && x0 <= clip_right
        const uint32x4_t m_ge = vcgeq_f32(vx1, v_left);
        const uint32x4_t m_le = vcleq_f32(vx0, v_right);
        const uint32x4_t mask = vandq_u32(m_ge, m_le);

        alignas(16) std::uint32_t lanes[4];
        vst1q_u32(lanes, mask);
        if (lanes[0] != 0u) out_visible.push_back(static_cast<std::uint32_t>(i + 0));
        if (lanes[1] != 0u) out_visible.push_back(static_cast<std::uint32_t>(i + 1));
        if (lanes[2] != 0u) out_visible.push_back(static_cast<std::uint32_t>(i + 2));
        if (lanes[3] != 0u) out_visible.push_back(static_cast<std::uint32_t>(i + 3));
    }
#endif
    for (; i < count; ++i) {
        if (x1[i] >= clip_left && x0[i] <= clip_right) {
            out_visible.push_back(static_cast<std::uint32_t>(i));
        }
    }
    return static_cast<std::uint32_t>(out_visible.size());
}

/// Coalesces micro-slices narrower than `min_pixel_width` (default 1.5 px) sharing the same
/// row key into a single merged density bar so zoomed-out traces remain fast and readable.
struct CoalesceKeyBucket {
    bool active = false;
    std::uint64_t row_key = 0;
    float x0 = 0.0f;
    float x1 = 0.0f;
    float y = 0.0f;
    float h = 0.0f;
    std::uint32_t color_abgr = 0;
    std::uint32_t flags = 0;
    std::uint32_t count = 0;
};

inline void flush_coalesce_bucket(
    CoalesceKeyBucket& b,
    std::vector<GpuRectInstance>& out_instances,
    std::uint32_t& coalesced_counter
) {
    if (!b.active) {
        return;
    }
    GpuRectInstance inst{};
    inst.x = b.x0;
    inst.y = b.y;
    inst.w = std::max(1.25f, b.x1 - b.x0);
    inst.h = b.h;
    inst.color_abgr = b.color_abgr;
    inst.flags = b.flags | ((b.count > 1u) ? (1u << 3) : 0u);
    inst.corner_radius = (b.count > 1u) ? 0.5f : 2.0f;
    inst.border_width = (b.flags & (1u << 2)) ? 2.0f : 0.0f;
    out_instances.push_back(inst);
    if (b.count > 1u) {
        coalesced_counter += (b.count - 1u);
    }
    b.active = false;
    b.count = 0;
}

/// Performs SIMD-accelerated LOD check: for 4 intervals at once, returns whether
/// width is `< lod_threshold_px` (`1` in bitmask lane) using NEON or scalar code.
inline std::uint32_t classify_micro_slices_4(
    const float x0[4],
    const float x1[4],
    float lod_threshold_px
) noexcept {
#if PTBF_HAS_NEON
    const float32x4_t vx0 = vld1q_f32(x0);
    const float32x4_t vx1 = vld1q_f32(x1);
    const float32x4_t vw = vsubq_f32(vx1, vx0);
    const float32x4_t vthr = vdupq_n_f32(lod_threshold_px);
    const uint32x4_t m = vcltq_f32(vw, vthr);
    alignas(16) std::uint32_t lanes[4];
    vst1q_u32(lanes, m);
    return (lanes[0] ? 1u : 0u) | (lanes[1] ? 2u : 0u) | (lanes[2] ? 4u : 0u) | (lanes[3] ? 8u : 0u);
#else
    std::uint32_t bits = 0u;
    for (int k = 0; k < 4; ++k) {
        if ((x1[k] - x0[k]) < lod_threshold_px) {
            bits |= (1u << k);
        }
    }
    return bits;
#endif
}

} // namespace ptbf::cull

#endif // PTBUGFINDER_SIMD_CULLER_HPP
