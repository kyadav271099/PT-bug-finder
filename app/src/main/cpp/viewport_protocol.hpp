#ifndef PTBUGFINDER_VIEWPORT_PROTOCOL_HPP
#define PTBUGFINDER_VIEWPORT_PROTOCOL_HPP

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <string_view>

namespace ptbf::proto {

inline constexpr std::uint32_t kViewportMagic = 0x50544246u; // "PTBF"
inline constexpr std::uint32_t kViewportFormatVersion = 1u;

// Track kinds emitted by Rust viewport_bridge.rs.
inline constexpr std::uint32_t kTrackKindThread = 0u;
inline constexpr std::uint32_t kTrackKindCounter = 1u;
inline constexpr std::uint32_t kTrackKindAsync = 2u;

// Slice flags.
inline constexpr std::uint16_t kSliceFlagInstant = 1u << 0;
inline constexpr std::uint16_t kSliceFlagJank = 1u << 1;
inline constexpr std::uint16_t kSliceFlagError = 1u << 2;

// Flamegraph flags.
inline constexpr std::uint16_t kFlameFlagMatchedSearch = 1u << 0;

// Thread state codes matching Rust viewport_bridge.rs.
inline constexpr std::uint8_t kThreadStateRunning = 0u;
inline constexpr std::uint8_t kThreadStateRunnable = 1u;
inline constexpr std::uint8_t kThreadStateSleeping = 2u;
inline constexpr std::uint8_t kThreadStateUninterruptible = 3u;
inline constexpr std::uint8_t kThreadStateStopped = 4u;
inline constexpr std::uint8_t kThreadStateDead = 5u;

// Hit-test item types returned to Kotlin/Compose.
inline constexpr std::int32_t kHitNone = 0;
inline constexpr std::int32_t kHitSlice = 1;
inline constexpr std::int32_t kHitSched = 2;
inline constexpr std::int32_t kHitThreadState = 3;
inline constexpr std::int32_t kHitJank = 4;
inline constexpr std::int32_t kHitFlame = 5;
inline constexpr std::int32_t kHitTrackHeader = 6;

// Active view mode rendered by Vulkan.
inline constexpr std::int32_t kViewModeTimeline = 0;
inline constexpr std::int32_t kViewModeFlamegraph = 1;

// Packed little-endian POD structs matching app/src/main/rust/src/viewport_bridge.rs byte-for-byte.
#pragma pack(push, 1)

struct ViewportHeader {
    std::uint32_t magic;
    std::uint32_t version;
    std::uint32_t total_bytes;
    std::uint32_t flags;
    std::int64_t ts_start_ns;
    std::int64_t ts_end_ns;
    std::uint32_t track_offset;
    std::uint32_t track_count;
    std::uint32_t slice_offset;
    std::uint32_t slice_count;
    std::uint32_t sched_offset;
    std::uint32_t sched_count;
    std::uint32_t state_offset;
    std::uint32_t state_count;
    std::uint32_t counter_offset;
    std::uint32_t counter_count;
    std::uint32_t jank_offset;
    std::uint32_t jank_count;
    std::uint32_t flow_offset;
    std::uint32_t flow_count;
    std::uint32_t flame_offset;
    std::uint32_t flame_count;
    std::uint32_t string_pool_offset;
    std::uint32_t string_pool_bytes;
};

struct BinaryTrack {
    std::int64_t track_id;
    std::uint32_t name_offset;
    std::uint32_t name_len;
    std::uint32_t kind;
    std::uint32_t flags;
    std::int32_t upid;
    std::int32_t utid;
};

struct BinarySlice {
    std::int64_t slice_id;
    std::uint32_t track_index;
    std::uint16_t depth;
    std::uint16_t flags;
    std::int64_t ts_start_ns;
    std::int64_t dur_ns;
    std::uint32_t name_offset;
    std::uint32_t name_len;
    std::uint32_t color_rgba;
    std::uint32_t reserved;
};

struct BinarySched {
    std::int64_t ts_start_ns;
    std::int64_t dur_ns;
    std::int32_t cpu;
    std::int32_t prio;
    std::int32_t utid;
    std::uint32_t color_rgba;
};

struct BinaryThreadState {
    std::int64_t ts_start_ns;
    std::int64_t dur_ns;
    std::int32_t utid;
    std::uint8_t state_code;
    std::uint8_t io_wait;
    std::uint16_t reserved;
};

struct BinaryCounterPoint {
    std::int64_t ts_ns;
    double value;
    std::uint32_t track_index;
    std::uint32_t reserved;
};

struct BinaryJankMarker {
    std::int64_t ts_start_ns;
    std::int64_t dur_ns;
    std::int32_t pid;
    std::uint32_t jank_mask;
    std::uint32_t color_rgba;
    std::uint32_t reserved;
};

struct BinaryFlowEdge {
    std::int64_t flow_id;
    std::int64_t slice_out;
    std::int64_t slice_in;
};

struct BinaryFlameRect {
    float x_start;
    float x_width;
    std::uint16_t depth;
    std::uint16_t flags;
    std::uint32_t name_offset;
    std::uint32_t name_len;
    std::uint32_t color_rgba;
    double value;
};

#pragma pack(pop)

// Compile-time 1:1 ABI layout assertions with Rust viewport_bridge.rs.
static_assert(sizeof(ViewportHeader) == 104, "ViewportHeader must be 104 bytes");
static_assert(sizeof(BinaryTrack) == 32, "BinaryTrack must be 32 bytes");
static_assert(sizeof(BinarySlice) == 48, "BinarySlice must be 48 bytes");
static_assert(sizeof(BinarySched) == 32, "BinarySched must be 32 bytes");
static_assert(sizeof(BinaryThreadState) == 24, "BinaryThreadState must be 24 bytes");
static_assert(sizeof(BinaryCounterPoint) == 24, "BinaryCounterPoint must be 24 bytes");
static_assert(sizeof(BinaryJankMarker) == 32, "BinaryJankMarker must be 32 bytes");
static_assert(sizeof(BinaryFlowEdge) == 24, "BinaryFlowEdge must be 24 bytes");
static_assert(sizeof(BinaryFlameRect) == 32, "BinaryFlameRect must be 32 bytes");

/// Non-owning validated view into a binary viewport buffer.
struct ViewportView {
    const std::uint8_t* base = nullptr;
    std::size_t size = 0;
    ViewportHeader header{};

    const BinaryTrack* tracks = nullptr;
    const BinarySlice* slices = nullptr;
    const BinarySched* scheds = nullptr;
    const BinaryThreadState* states = nullptr;
    const BinaryCounterPoint* counters = nullptr;
    const BinaryJankMarker* janks = nullptr;
    const BinaryFlowEdge* flows = nullptr;
    const BinaryFlameRect* flames = nullptr;
    const char* string_pool = nullptr;

    [[nodiscard]] bool valid() const noexcept { return base != nullptr && size >= sizeof(ViewportHeader); }

    [[nodiscard]] std::string_view lookup_string(std::uint32_t offset, std::uint32_t len) const noexcept {
        if (string_pool == nullptr || len == 0) {
            return {};
        }
        const std::uint64_t end = static_cast<std::uint64_t>(offset) + static_cast<std::uint64_t>(len);
        if (end > header.string_pool_bytes) {
            return {};
        }
        return std::string_view(string_pool + offset, len);
    }
};

namespace detail {
inline bool check_section(std::size_t total_bytes, std::uint32_t offset, std::uint32_t count, std::size_t elem_size) noexcept {
    if (count == 0) {
        return offset <= total_bytes;
    }
    const std::uint64_t span = static_cast<std::uint64_t>(count) * static_cast<std::uint64_t>(elem_size);
    const std::uint64_t end = static_cast<std::uint64_t>(offset) + span;
    return end <= static_cast<std::uint64_t>(total_bytes);
}
} // namespace detail

/// Validates magic, version, and every section offset/count against `byte_len`.
inline bool parse_viewport_buffer(const void* data, std::size_t byte_len, ViewportView& out) noexcept {
    out = ViewportView{};
    if (data == nullptr || byte_len < sizeof(ViewportHeader)) {
        return false;
    }
    const auto* bytes = static_cast<const std::uint8_t*>(data);
    ViewportHeader hdr{};
    std::memcpy(&hdr, bytes, sizeof(ViewportHeader));

    if (hdr.magic != kViewportMagic || hdr.version != kViewportFormatVersion) {
        return false;
    }
    if (hdr.total_bytes < sizeof(ViewportHeader) || hdr.total_bytes > byte_len) {
        return false;
    }
    const std::size_t total = hdr.total_bytes;
    if (!detail::check_section(total, hdr.track_offset, hdr.track_count, sizeof(BinaryTrack)) ||
        !detail::check_section(total, hdr.slice_offset, hdr.slice_count, sizeof(BinarySlice)) ||
        !detail::check_section(total, hdr.sched_offset, hdr.sched_count, sizeof(BinarySched)) ||
        !detail::check_section(total, hdr.state_offset, hdr.state_count, sizeof(BinaryThreadState)) ||
        !detail::check_section(total, hdr.counter_offset, hdr.counter_count, sizeof(BinaryCounterPoint)) ||
        !detail::check_section(total, hdr.jank_offset, hdr.jank_count, sizeof(BinaryJankMarker)) ||
        !detail::check_section(total, hdr.flow_offset, hdr.flow_count, sizeof(BinaryFlowEdge)) ||
        !detail::check_section(total, hdr.flame_offset, hdr.flame_count, sizeof(BinaryFlameRect)) ||
        !detail::check_section(total, hdr.string_pool_offset, hdr.string_pool_bytes, 1)) {
        return false;
    }

    out.base = bytes;
    out.size = total;
    out.header = hdr;
    out.tracks = reinterpret_cast<const BinaryTrack*>(bytes + hdr.track_offset);
    out.slices = reinterpret_cast<const BinarySlice*>(bytes + hdr.slice_offset);
    out.scheds = reinterpret_cast<const BinarySched*>(bytes + hdr.sched_offset);
    out.states = reinterpret_cast<const BinaryThreadState*>(bytes + hdr.state_offset);
    out.counters = reinterpret_cast<const BinaryCounterPoint*>(bytes + hdr.counter_offset);
    out.janks = reinterpret_cast<const BinaryJankMarker*>(bytes + hdr.jank_offset);
    out.flows = reinterpret_cast<const BinaryFlowEdge*>(bytes + hdr.flow_offset);
    out.flames = reinterpret_cast<const BinaryFlameRect*>(bytes + hdr.flame_offset);
    out.string_pool = reinterpret_cast<const char*>(bytes + hdr.string_pool_offset);
    return true;
}

/// Converts Rust ARGB-packed `0xAARRGGBB` u32 into shader-ready float4 RGBA (linearized lightly).
inline void unpack_argb(std::uint32_t argb, float& r, float& g, float& b, float& a) noexcept {
    constexpr float kInv255 = 1.0f / 255.0f;
    a = static_cast<float>((argb >> 24) & 0xFFu) * kInv255;
    r = static_cast<float>((argb >> 16) & 0xFFu) * kInv255;
    g = static_cast<float>((argb >> 8) & 0xFFu) * kInv255;
    b = static_cast<float>(argb & 0xFFu) * kInv255;
}

/// Packs float4 RGBA (0..1) into `0xAABBGGRR` for direct GLSL `unpackUnorm4x8` consumption.
inline std::uint32_t pack_abgr_unorm(float r, float g, float b, float a) noexcept {
    auto clamp_u8 = [](float v) -> std::uint32_t {
        if (v <= 0.0f) return 0u;
        if (v >= 1.0f) return 255u;
        return static_cast<std::uint32_t>(v * 255.0f + 0.5f);
    };
    return clamp_u8(r) | (clamp_u8(g) << 8) | (clamp_u8(b) << 16) | (clamp_u8(a) << 24);
}

/// Converts Rust `0xAARRGGBB` directly to `0xAABBGGRR` (swaps R and B channels).
inline std::uint32_t argb_to_abgr(std::uint32_t argb) noexcept {
    const std::uint32_t a = argb & 0xFF000000u;
    const std::uint32_t r = (argb >> 16) & 0x000000FFu;
    const std::uint32_t g = argb & 0x0000FF00u;
    const std::uint32_t b = (argb & 0x000000FFu) << 16;
    return a | b | g | r;
}

} // namespace ptbf::proto

#endif // PTBUGFINDER_VIEWPORT_PROTOCOL_HPP
