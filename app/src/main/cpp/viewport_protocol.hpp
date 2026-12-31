#ifndef PTBUGFINDER_VIEWPORT_PROTOCOL_HPP
#define PTBUGFINDER_VIEWPORT_PROTOCOL_HPP

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <limits>
#include <string_view>

namespace ptbf::proto {

inline constexpr std::uint32_t kViewportMagic = 0x50544246u; // "PTBF"
inline constexpr std::uint32_t kViewportFormatVersion = 1u;
inline constexpr std::size_t kMaxViewportBufferBytes = 8u * 1024u * 1024u; // 8 MiB hard cap

enum class ParseStatus : std::uint8_t {
    Ok = 0,
    NullInput,
    TruncatedHeader,
    MagicMismatch,
    VersionMismatch,
    TotalBytesTooSmall,
    TotalBytesExceedsCap,
    TotalBytesExceedsInput,
    SectionOverflow,
};

inline const char* parse_status_name(ParseStatus status) noexcept {
    switch (status) {
        case ParseStatus::Ok: return "ok";
        case ParseStatus::NullInput: return "null_input";
        case ParseStatus::TruncatedHeader: return "truncated_header";
        case ParseStatus::MagicMismatch: return "magic_mismatch";
        case ParseStatus::VersionMismatch: return "version_mismatch";
        case ParseStatus::TotalBytesTooSmall: return "total_bytes_too_small";
        case ParseStatus::TotalBytesExceedsCap: return "total_bytes_exceeds_8mb_cap";
        case ParseStatus::TotalBytesExceedsInput: return "total_bytes_exceeds_input";
        case ParseStatus::SectionOverflow: return "section_overflow";
    }
    return "unknown";
}

// Track kinds emitted by Rust viewport_bridge.rs.
inline constexpr std::uint32_t kTrackKindThread = 0u;
inline constexpr std::uint32_t kTrackKindCounter = 1u;
inline constexpr std::uint32_t kTrackKindAsync = 2u;

// Track flags emitted by Rust viewport_bridge.rs.
inline constexpr std::uint32_t kTrackFlagVirtual = 1u << 0;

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
    std::uint32_t total_track_count;
    float total_content_height_px;
};

struct BinaryTrack {
    std::int64_t track_id;
    std::uint32_t name_offset;
    std::uint32_t name_len;
    std::uint32_t kind;
    std::uint32_t flags;
    std::int32_t upid;
    std::int32_t utid;
    std::uint32_t world_index;
    float y_offset;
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
static_assert(sizeof(ViewportHeader) == 112, "ViewportHeader must be 112 bytes");
static_assert(sizeof(BinaryTrack) == 40, "BinaryTrack must be 40 bytes");
static_assert(sizeof(BinarySlice) == 48, "BinarySlice must be 48 bytes");
static_assert(sizeof(BinarySched) == 32, "BinarySched must be 32 bytes");
static_assert(sizeof(BinaryThreadState) == 24, "BinaryThreadState must be 24 bytes");
static_assert(sizeof(BinaryCounterPoint) == 24, "BinaryCounterPoint must be 24 bytes");
static_assert(sizeof(BinaryJankMarker) == 32, "BinaryJankMarker must be 32 bytes");
static_assert(sizeof(BinaryFlowEdge) == 24, "BinaryFlowEdge must be 24 bytes");
static_assert(sizeof(BinaryFlameRect) == 32, "BinaryFlameRect must be 32 bytes");
static_assert(offsetof(ViewportHeader, ts_start_ns) == 16, "ViewportHeader::ts_start_ns offset mismatch");
static_assert(offsetof(ViewportHeader, ts_end_ns) == 24, "ViewportHeader::ts_end_ns offset mismatch");
static_assert(offsetof(ViewportHeader, track_offset) == 32, "ViewportHeader::track_offset offset mismatch");
static_assert(offsetof(ViewportHeader, string_pool_offset) == 96, "ViewportHeader::string_pool_offset offset mismatch");
static_assert(offsetof(ViewportHeader, string_pool_bytes) == 100, "ViewportHeader::string_pool_bytes offset mismatch");
static_assert(offsetof(ViewportHeader, total_track_count) == 104, "ViewportHeader::total_track_count offset mismatch");
static_assert(offsetof(ViewportHeader, total_content_height_px) == 108, "ViewportHeader::total_content_height_px offset mismatch");
static_assert(offsetof(BinaryTrack, world_index) == 32, "BinaryTrack::world_index offset mismatch");
static_assert(offsetof(BinaryTrack, y_offset) == 36, "BinaryTrack::y_offset offset mismatch");
static_assert(offsetof(BinarySlice, ts_start_ns) == 16, "BinarySlice::ts_start_ns offset mismatch");
static_assert(offsetof(BinarySlice, dur_ns) == 24, "BinarySlice::dur_ns offset mismatch");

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
    const std::uint64_t total64 = static_cast<std::uint64_t>(total_bytes);
    const std::uint64_t off64 = static_cast<std::uint64_t>(offset);
    if (off64 > total64) {
        return false;
    }
    if (count == 0u) {
        return true;
    }
    if (offset < sizeof(ViewportHeader)) {
        return false;
    }
    const std::uint64_t max_u64 = std::numeric_limits<std::uint64_t>::max();
    const std::uint64_t elem64 = static_cast<std::uint64_t>(elem_size);
    const std::uint64_t cnt64 = static_cast<std::uint64_t>(count);
    if (elem64 > 0u && cnt64 > max_u64 / elem64) {
        return false;
    }
    const std::uint64_t span = cnt64 * elem64;
    if (span > max_u64 - off64) {
        return false;
    }
    return (off64 + span) <= total64;
}
} // namespace detail

/// Validates magic, version, 8 MiB cap, and every section offset/count against `byte_len`,
/// returning exact failure status and section name when rejected.
inline bool parse_viewport_buffer_ex(
    const void* data,
    std::size_t byte_len,
    ViewportView& out,
    ParseStatus* out_status,
    const char** out_detail
) noexcept {
    auto fail = [out_status, out_detail](ParseStatus status, const char* detail) noexcept -> bool {
        if (out_status != nullptr) {
            *out_status = status;
        }
        if (out_detail != nullptr) {
            *out_detail = detail;
        }
        return false;
    };

    out = ViewportView{};
    if (data == nullptr) {
        return fail(ParseStatus::NullInput, "buffer_ptr_null");
    }
    if (byte_len < sizeof(ViewportHeader)) {
        return fail(ParseStatus::TruncatedHeader, "header_lt_112");
    }
    const auto* bytes = static_cast<const std::uint8_t*>(data);
    ViewportHeader hdr{};
    std::memcpy(&hdr, bytes, sizeof(ViewportHeader));

    if (hdr.magic != kViewportMagic) {
        return fail(ParseStatus::MagicMismatch, "expected_PTBF");
    }
    if (hdr.version != kViewportFormatVersion) {
        return fail(ParseStatus::VersionMismatch, "expected_v1");
    }
    if (hdr.total_bytes < sizeof(ViewportHeader)) {
        return fail(ParseStatus::TotalBytesTooSmall, "total_bytes_lt_header");
    }
    if (static_cast<std::size_t>(hdr.total_bytes) > kMaxViewportBufferBytes) {
        return fail(ParseStatus::TotalBytesExceedsCap, "total_bytes_gt_8mb");
    }
    if (static_cast<std::size_t>(hdr.total_bytes) > byte_len) {
        return fail(ParseStatus::TotalBytesExceedsInput, "total_bytes_gt_byte_len");
    }

    const std::size_t total = hdr.total_bytes;
    if (!detail::check_section(total, hdr.track_offset, hdr.track_count, sizeof(BinaryTrack))) {
        return fail(ParseStatus::SectionOverflow, "tracks");
    }
    if (!detail::check_section(total, hdr.slice_offset, hdr.slice_count, sizeof(BinarySlice))) {
        return fail(ParseStatus::SectionOverflow, "slices");
    }
    if (!detail::check_section(total, hdr.sched_offset, hdr.sched_count, sizeof(BinarySched))) {
        return fail(ParseStatus::SectionOverflow, "scheds");
    }
    if (!detail::check_section(total, hdr.state_offset, hdr.state_count, sizeof(BinaryThreadState))) {
        return fail(ParseStatus::SectionOverflow, "states");
    }
    if (!detail::check_section(total, hdr.counter_offset, hdr.counter_count, sizeof(BinaryCounterPoint))) {
        return fail(ParseStatus::SectionOverflow, "counters");
    }
    if (!detail::check_section(total, hdr.jank_offset, hdr.jank_count, sizeof(BinaryJankMarker))) {
        return fail(ParseStatus::SectionOverflow, "janks");
    }
    if (!detail::check_section(total, hdr.flow_offset, hdr.flow_count, sizeof(BinaryFlowEdge))) {
        return fail(ParseStatus::SectionOverflow, "flows");
    }
    if (!detail::check_section(total, hdr.flame_offset, hdr.flame_count, sizeof(BinaryFlameRect))) {
        return fail(ParseStatus::SectionOverflow, "flames");
    }
    if (!detail::check_section(total, hdr.string_pool_offset, hdr.string_pool_bytes, 1u)) {
        return fail(ParseStatus::SectionOverflow, "string_pool");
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

    if (out_status != nullptr) {
        *out_status = ParseStatus::Ok;
    }
    if (out_detail != nullptr) {
        *out_detail = "ok";
    }
    return true;
}

/// Validates magic, version, and every section offset/count against `byte_len`.
inline bool parse_viewport_buffer(const void* data, std::size_t byte_len, ViewportView& out) noexcept {
    return parse_viewport_buffer_ex(data, byte_len, out, nullptr, nullptr);
}

/// Converts Rust ARGB-packed `0xAARRGGBB` u32 into shader-ready float4 RGBA.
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
