#ifndef PTBUGFINDER_TIMELINE_CONTROLLER_HPP
#define PTBUGFINDER_TIMELINE_CONTROLLER_HPP

#include "font_atlas.hpp"
#include "simd_culler.hpp"
#include "viewport_protocol.hpp"

#include <array>
#include <atomic>
#include <cstdint>
#include <mutex>
#include <unordered_map>
#include <vector>

namespace ptbf::timeline {

/// GPU line vertex record (24 bytes, matches `shaders/line.vert`).
struct GpuLineVertex {
    float x;
    float y;
    std::uint32_t color_abgr;
    std::uint32_t flags;
    float reserved0;
    float reserved1;
};
static_assert(sizeof(GpuLineVertex) == 24, "GpuLineVertex must be 24 bytes");

/// GPU glyph instance record (40 bytes, matches `shaders/text.vert`).
struct GpuGlyphInstance {
    float x;
    float y;
    float w;
    float h;
    float u0;
    float v0;
    float u1;
    float v1;
    std::uint32_t color_abgr;
    std::uint32_t reserved;
};
static_assert(sizeof(GpuGlyphInstance) == 40, "GpuGlyphInstance must be 40 bytes");

struct HitResult {
    std::int32_t item_type = proto::kHitNone;
    std::int64_t item_id = -1;
    std::int64_t track_id = -1;
    std::int64_t ts_ns = 0;
};

struct ViewportWindow {
    std::int64_t view_start_ns = 0;
    std::int64_t view_end_ns = 0;
    float scroll_y_px = 0.0f;
    std::int64_t area_start_ns = 0;
    std::int64_t area_end_ns = 0;
    bool needs_refresh = false;
};

struct FrameGeometry {
    std::vector<cull::GpuRectInstance> rects;
    std::vector<GpuLineVertex> lines;
    std::vector<GpuGlyphInstance> glyphs;
    std::uint32_t input_slice_count = 0;
    std::uint32_t visible_slice_count = 0;
    std::uint32_t coalesced_slice_count = 0;
};

struct PerfStats {
    float fps = 0.0f;
    float cpu_frame_ms = 0.0f;
    float gpu_frame_ms = 0.0f;
    float thermal_headroom = -1.0f;
    float target_hz = 0.0f;
    std::uint32_t draw_calls = 0;
    std::uint32_t visible_rects = 0;
    std::uint32_t coalesced_slices = 0;
    std::uint32_t vulkan_version = 0;
    std::uint32_t host_image_copy = 0;
    std::uint32_t dynamic_rendering = 0;
    std::uint32_t thermally_throttled = 0;
};

/// Owns the latest validated viewport buffer, touch/pinch/fling physics, selection state,
/// hit-testing, and builds batched GPU geometry ready for zero-copy Vulkan SSBO upload.
class TimelineController {
public:
    TimelineController();

    /// Updates logical viewport dimensions and density.
    /// Horizontal `[viewStartNs, viewEndNs]` is strictly invariant across surface resizes
    /// (e.g., opening the IME keyboard or bottom sheets).
    void set_viewport_size(float width_px, float height_px, float density) noexcept;
    void set_view_mode(std::int32_t mode) noexcept;
    void set_selected_item(std::int32_t item_type, std::int64_t item_id) noexcept;
    void set_search_highlight_slice_id(std::int64_t slice_id) noexcept;

    /// Locks/unlocks touch pan, pinch-zoom, fling inertia, and area-select drag events
    /// (e.g., while typing in the Timeline search bar). Cancels active fling/drag on lock.
    void set_input_locked(bool locked) noexcept;
    [[nodiscard]] bool is_input_locked() const noexcept;

    /// Copies & validates a binary viewport packet emitted by Rust `viewport_bridge.rs`.
    bool upload_viewport_buffer(const void* data, std::size_t byte_len);

    /// Copies & validates a binary viewport packet, returning exact parse status/detail on failure.
    bool upload_viewport_buffer_checked(
        const void* data,
        std::size_t byte_len,
        proto::ParseStatus* out_status,
        const char** out_detail
    );

    /// Touch scroll/pan/zoom/fling physics APIs. Returns true if another frame should be rendered.
    /// `on_scroll` follows Android `GestureDetector.onScroll` (`distanceX = prevX - currX`,
    /// `distanceY = prevY - currY`): positive values pan right (later time) and scroll down tracks.
    bool on_scroll(float dx_px, float dy_px) noexcept;
    /// `on_pan` follows raw pointer-delta convention (`dx = currX - prevX`, `dy = currY - prevY`):
    /// positive `dx` drags content right (pans backward in time), positive `dy` drags content down.
    bool on_pan(float dx_px, float dy_px) noexcept;
    bool on_pinch_zoom(float focal_x_px, float scale_factor) noexcept;
    bool on_fling(float velocity_x_px_s, float velocity_y_px_s) noexcept;
    bool step_physics(float dt_sec) noexcept;

    /// Area selection overlay.
    void start_area_select(float x_px, float y_px) noexcept;
    void update_area_select(float x_px, float y_px) noexcept;
    void finish_area_select() noexcept;
    void clear_area_select() noexcept;

    /// Smoothly animates viewport to `[ts_start_ns, ts_end_ns]` and optional track.
    void focus_range(std::int64_t ts_start_ns, std::int64_t ts_end_ns, std::int64_t track_id) noexcept;

    /// Exact screen-space hit-test. Returns `kHitNone` when tapping empty space.
    HitResult hit_test(float x_px, float y_px) const;

    /// Releases auxiliary caches under Android memory pressure.
    void trim_memory(int level);

    /// Builds instanced rect, line, and SDF glyph batches for the active frame.
    void build_frame_geometry(
        const font::AtlasData& atlas,
        bool thermal_throttle,
        FrameGeometry& out
    );

    [[nodiscard]] bool has_active_animation() const noexcept;
    [[nodiscard]] bool needs_viewport_refresh() const noexcept;
    [[nodiscard]] ViewportWindow get_viewport_window() const noexcept;
    [[nodiscard]] std::int64_t view_start_ns() const noexcept;
    [[nodiscard]] std::int64_t view_end_ns() const noexcept;
    [[nodiscard]] float scroll_y_px() const noexcept;
    [[nodiscard]] std::int32_t view_mode() const noexcept;
    [[nodiscard]] std::uint32_t track_count() const noexcept;
    [[nodiscard]] std::uint32_t slice_count() const noexcept;
    [[nodiscard]] std::uint32_t flame_count() const noexcept;
    [[nodiscard]] bool consume_dirty() noexcept;
    void mark_dirty() noexcept;

private:
    static constexpr std::size_t kMaxSchedCpuRows = 8u;

    struct TrackLayout {
        std::uint32_t track_index = 0;
        std::int64_t track_id = 0;
        std::uint32_t kind = 0;
        float y_top = 0.0f;
        float height = 0.0f;
        std::uint16_t max_depth = 1;
    };

    void rebuild_layout_locked();
    void clamp_horizontal_view_locked() noexcept;
    float max_vertical_scroll_locked() const noexcept;
    void clamp_vertical_scroll_locked() noexcept;
    void clamp_view_locked() noexcept;
    [[nodiscard]] bool needs_viewport_refresh_locked() const noexcept;
    [[nodiscard]] bool is_flamegraph_buffer_locked() const noexcept;
    [[nodiscard]] bool is_flamegraph_active_locked() const noexcept;
    [[nodiscard]] float compute_sched_strip_height_locked() const noexcept;
    [[nodiscard]] int sched_row_for_cpu_locked(std::int32_t cpu) const noexcept;
    float time_to_x_locked(std::int64_t ts_ns) const noexcept;
    std::int64_t x_to_time_locked(float x_px) const noexcept;
    void emit_text(
        const font::AtlasData& atlas,
        std::string_view text,
        float x,
        float y,
        float max_w,
        float glyph_h,
        std::uint32_t color_abgr,
        std::vector<GpuGlyphInstance>& out
    ) const;
    void emit_line(
        float x0, float y0,
        float x1, float y1,
        std::uint32_t color_abgr,
        std::uint32_t flags,
        std::vector<GpuLineVertex>& out
    ) const;

    mutable std::mutex mutex_;
    std::vector<std::uint8_t> raw_buffer_;
    proto::ViewportView view_{};
    std::vector<TrackLayout> track_layouts_;
    std::unordered_map<std::int64_t, std::size_t> slice_id_to_index_;

    float viewport_w_ = 1080.0f;
    float viewport_h_ = 2200.0f;
    float density_ = 2.75f;
    float header_w_ = 180.0f;
    float ruler_h_ = 56.0f;
    float jank_strip_h_ = 49.5f;
    float sched_strip_h_ = 0.0f;
    float total_content_h_ = 0.0f;
    float flame_content_h_ = 0.0f;
    std::uint32_t total_track_count_ = 0u;

    std::uint32_t sched_cpu_rows_ = 0u;
    std::array<std::int32_t, kMaxSchedCpuRows> sched_cpu_ids_{};

    std::int32_t view_mode_ = proto::kViewModeTimeline;
    bool buffer_is_flamegraph_only_ = false;
    bool has_timeline_bounds_ = false;
    std::int64_t trace_start_ns_ = 0;
    std::int64_t trace_end_ns_ = 1'000'000'000LL;
    std::int64_t view_start_ns_ = 0;
    std::int64_t view_end_ns_ = 1'000'000'000LL;
    float scroll_y_ = 0.0f;

    // Exact bounds of the last uploaded buffer from Rust for smooth overscan & refresh gating.
    bool has_cached_window_ = false;
    std::int64_t uploaded_start_ns_ = 0;
    std::int64_t uploaded_end_ns_ = 0;
    std::int64_t uploaded_ref_span_ns_ = 1'000'000'000LL;
    float uploaded_scroll_y_ = 0.0f;

    // Input lock flag (e.g., active search keyboard focus).
    std::atomic<bool> input_locked_{ false };

    // Fling inertia state.
    float vel_x_px_s_ = 0.0f;
    float vel_y_px_s_ = 0.0f;
    bool flinging_ = false;

    // Focus range animation state.
    bool focusing_ = false;
    std::int64_t focus_from_start_ = 0;
    std::int64_t focus_from_end_ = 0;
    std::int64_t focus_to_start_ = 0;
    std::int64_t focus_to_end_ = 0;
    float focus_from_y_ = 0.0f;
    float focus_to_y_ = 0.0f;
    float focus_progress_ = 0.0f;

    // Area selection state.
    bool area_active_ = false;
    bool area_dragging_ = false;
    float area_x0_ = 0.0f;
    float area_x1_ = 0.0f;
    float area_y0_ = 0.0f;
    float area_y1_ = 0.0f;

    // Selected item & search highlight.
    std::int32_t selected_type_ = proto::kHitNone;
    std::int64_t selected_id_ = -1;
    std::int64_t search_slice_id_ = -1;

    // Reusable scratch buffers for zero-churn SIMD culling.
    std::vector<float> scratch_x0_;
    std::vector<float> scratch_x1_;
    std::vector<std::uint32_t> scratch_visible_;

    bool dirty_ = true;
};

} // namespace ptbf::timeline

#endif // PTBUGFINDER_TIMELINE_CONTROLLER_HPP
