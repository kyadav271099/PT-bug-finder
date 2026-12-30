#include "timeline_controller.hpp"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>

namespace ptbf::timeline {

namespace {
constexpr std::int64_t kMinZoomSpanNs = 500LL;
constexpr float kMinTrackHeightDp = 40.0f;
constexpr float kSliceRowHeightDp = 22.0f;
constexpr float kCounterTrackHeightDp = 56.0f;
constexpr float kHeaderWidthDp = 92.0f;
constexpr float kRulerHeightDp = 28.0f;
constexpr float kJankStripHeightDp = 18.0f;
constexpr float kSchedRowHeightDp = 11.0f;
constexpr float kSchedStripBottomGapDp = 4.0f;

// Header flag bit emitted by Rust viewport_bridge.rs for lean flamegraph-only packets.
constexpr std::uint32_t kHeaderFlagFlamegraphOnly = 1u;

inline std::uint32_t thread_state_color_abgr(std::uint8_t code) noexcept {
    switch (code) {
        case proto::kThreadStateRunning: return proto::argb_to_abgr(0xFF10B981u);         // Emerald
        case proto::kThreadStateRunnable: return proto::argb_to_abgr(0xFF84CC16u);        // Lime
        case proto::kThreadStateSleeping: return proto::argb_to_abgr(0xFF334155u);        // Slate
        case proto::kThreadStateUninterruptible: return proto::argb_to_abgr(0xFFF97316u); // Orange (D-state)
        case proto::kThreadStateStopped: return proto::argb_to_abgr(0xFFEF4444u);         // Red
        default: return proto::argb_to_abgr(0xFF475569u);
    }
}

inline std::uint32_t jank_color_abgr(const proto::BinaryJankMarker& j) noexcept {
    const bool app_jank = (j.jank_mask & 8u) != 0u;
    const bool sf_jank = (j.jank_mask & (2u | 4u | 32u | 256u)) != 0u;
    if (app_jank) {
        return proto::argb_to_abgr(0xFFEF4444u); // Red: AppDeadlineMissed
    }
    if (sf_jank) {
        return proto::argb_to_abgr(0xFFF97316u); // Orange: SurfaceFlinger deadline/stuffing
    }
    if (j.color_rgba != 0u) {
        return proto::argb_to_abgr(j.color_rgba);
    }
    return proto::argb_to_abgr(0xFFF59E0Bu); // Amber: DisplayHAL / slow frame
}

inline std::string_view jank_short_label(std::uint32_t mask) noexcept {
    const bool app_jank = (mask & 8u) != 0u;
    const bool sf_jank = (mask & (2u | 4u | 32u | 256u)) != 0u;
    if (app_jank && sf_jank) return "APP+SF";
    if (app_jank) return "APP";
    if (sf_jank) return "SF";
    if ((mask & 1u) != 0u) return "HAL";
    if ((mask & 64u) != 0u) return "STUFF";
    return "JANK";
}

inline std::string_view format_time_tick(std::int64_t rel_ns, std::int64_t span_ns, char* buf, std::size_t buf_sz) noexcept {
    if (span_ns < 100'000LL) {
        const int n = std::snprintf(buf, buf_sz, "%.1f us", static_cast<double>(rel_ns) * 1e-3);
        return (n > 0) ? std::string_view(buf, static_cast<std::size_t>(std::min(n, static_cast<int>(buf_sz - 1)))) : std::string_view{};
    }
    if (span_ns < 100'000'000LL) {
        const int n = std::snprintf(buf, buf_sz, "%.2f ms", static_cast<double>(rel_ns) * 1e-6);
        return (n > 0) ? std::string_view(buf, static_cast<std::size_t>(std::min(n, static_cast<int>(buf_sz - 1)))) : std::string_view{};
    }
    const int n = std::snprintf(buf, buf_sz, "%.3f s", static_cast<double>(rel_ns) * 1e-9);
    return (n > 0) ? std::string_view(buf, static_cast<std::size_t>(std::min(n, static_cast<int>(buf_sz - 1)))) : std::string_view{};
}

inline bool detect_flamegraph_only_packet(const proto::ViewportHeader& hdr) noexcept {
    return ((hdr.flags & kHeaderFlagFlamegraphOnly) != 0u) ||
           (hdr.track_count == 0u &&
            hdr.slice_count == 0u &&
            hdr.sched_count == 0u &&
            hdr.jank_count == 0u &&
            hdr.flame_count > 0u);
}

inline std::uint32_t sched_fallback_color_abgr(std::int32_t cpu, std::uint32_t raw_argb) noexcept {
    if ((raw_argb & 0x00FFFFFFu) != 0u) {
        return (proto::argb_to_abgr(raw_argb) & 0x00FFFFFFu) | 0xE6000000u;
    }
    static constexpr std::uint32_t kCpuPalette[8] = {
        0xE638BDF8u, // Sky
        0xE610B981u, // Emerald
        0xE6A78BFAu, // Violet
        0xE6F59E0Bu, // Amber
        0xE622D3EEu, // Cyan
        0xE6FB7185u, // Rose
        0xE684CC16u, // Lime
        0xE6F97316u, // Orange
    };
    return proto::argb_to_abgr(kCpuPalette[static_cast<std::uint32_t>(std::max(0, cpu)) & 7u]);
}

/// Clips a vertical rect [y, y + h] to [clip_top, clip_bottom]. Returns false if empty.
inline bool clip_vertical_rect(float& y, float& h, float clip_top, float clip_bottom) noexcept {
    const float y0 = std::max(y, clip_top);
    const float y1 = std::min(y + h, clip_bottom);
    if (y1 <= y0) {
        return false;
    }
    y = y0;
    h = y1 - y0;
    return true;
}
} // namespace

TimelineController::TimelineController() = default;

void TimelineController::set_viewport_size(float width_px, float height_px, float density) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    // Ignore degenerate 0/1px transient sizes during IME keyboard or sheet layout transitions
    // once a valid viewport has already been established.
    if ((width_px <= 1.0f || height_px <= 1.0f) && viewport_w_ > 1.0f && viewport_h_ > 1.0f) {
        return;
    }
    viewport_w_ = std::max(1.0f, width_px);
    viewport_h_ = std::max(1.0f, height_px);
    density_ = std::clamp(density, 1.0f, 6.0f);
    header_w_ = std::min(viewport_w_ * 0.28f, kHeaderWidthDp * density_);
    ruler_h_ = kRulerHeightDp * density_;
    jank_strip_h_ = kJankStripHeightDp * density_;
    sched_strip_h_ = compute_sched_strip_height_locked();

    // CRITICAL: Keep horizontal [view_start_ns_, view_end_ns_] strictly invariant on resize.
    clamp_vertical_scroll_locked();
    dirty_ = true;
}

void TimelineController::set_view_mode(std::int32_t mode) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (view_mode_ != mode) {
        view_mode_ = mode;
        scroll_y_ = 0.0f;
        flinging_ = false;
        vel_x_px_s_ = 0.0f;
        vel_y_px_s_ = 0.0f;
        clamp_vertical_scroll_locked();
        dirty_ = true;
    }
}

void TimelineController::set_selected_item(std::int32_t item_type, std::int64_t item_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (selected_type_ != item_type || selected_id_ != item_id) {
        selected_type_ = item_type;
        selected_id_ = item_id;
        dirty_ = true;
    }
}

void TimelineController::set_search_highlight_slice_id(std::int64_t slice_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    search_slice_id_ = slice_id;
    dirty_ = true;
}

void TimelineController::set_input_locked(bool locked) noexcept {
    input_locked_.store(locked, std::memory_order_release);
    if (locked) {
        std::lock_guard<std::mutex> lock(mutex_);
        flinging_ = false;
        vel_x_px_s_ = 0.0f;
        vel_y_px_s_ = 0.0f;
        area_dragging_ = false;
    }
}

bool TimelineController::is_input_locked() const noexcept {
    return input_locked_.load(std::memory_order_acquire);
}

bool TimelineController::upload_viewport_buffer(const void* data, std::size_t byte_len) {
    return upload_viewport_buffer_checked(data, byte_len, nullptr, nullptr);
}

bool TimelineController::upload_viewport_buffer_checked(
    const void* data,
    std::size_t byte_len,
    proto::ParseStatus* out_status,
    const char** out_detail
) {
    proto::ViewportView parsed{};
    if (!proto::parse_viewport_buffer_ex(data, byte_len, parsed, out_status, out_detail)) {
        return false;
    }

    std::lock_guard<std::mutex> lock(mutex_);
    raw_buffer_.resize(parsed.size);
    std::memcpy(raw_buffer_.data(), data, parsed.size);
    if (!proto::parse_viewport_buffer_ex(raw_buffer_.data(), raw_buffer_.size(), view_, out_status, out_detail)) {
        raw_buffer_.clear();
        view_ = proto::ViewportView{};
        buffer_is_flamegraph_only_ = false;
        has_cached_window_ = false;
        has_timeline_bounds_ = false;
        sched_cpu_rows_ = 0u;
        sched_strip_h_ = 0.0f;
        total_content_h_ = 0.0f;
        total_track_count_ = 0u;
        flame_content_h_ = 0.0f;
        return false;
    }

    const bool flame_only = detect_flamegraph_only_packet(view_.header);
    buffer_is_flamegraph_only_ = flame_only;

    if (flame_only) {
        // Lean flamegraph-only buffer: NEVER disturb timeline bounds, zoom, pan, or overscan cache.
        rebuild_layout_locked();
        clamp_vertical_scroll_locked();
        dirty_ = true;
        return true;
    }

    const std::int64_t pkt_start = view_.header.ts_start_ns;
    const std::int64_t pkt_end = std::max(pkt_start + kMinZoomSpanNs, view_.header.ts_end_ns);
    const bool uninitialized_view =
        !has_timeline_bounds_ ||
        view_end_ns_ <= view_start_ns_ ||
        (view_start_ns_ == 0 && view_end_ns_ == 1'000'000'000LL);
    const bool disjoint_from_trace =
        has_timeline_bounds_ && (pkt_end < trace_start_ns_ || pkt_start > trace_end_ns_);

    if (uninitialized_view || disjoint_from_trace) {
        trace_start_ns_ = pkt_start;
        trace_end_ns_ = pkt_end;
        view_start_ns_ = pkt_start;
        view_end_ns_ = pkt_end;
        scroll_y_ = 0.0f;
        has_timeline_bounds_ = true;
    } else {
        // Expand known trace bounds monotonically across overlapping overscan fetches.
        trace_start_ns_ = std::min(trace_start_ns_, pkt_start);
        trace_end_ns_ = std::max(trace_end_ns_, pkt_end);
    }

    rebuild_layout_locked();
    clamp_view_locked();

    uploaded_start_ns_ = pkt_start;
    uploaded_end_ns_ = pkt_end;
    uploaded_ref_span_ns_ = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
    uploaded_scroll_y_ = scroll_y_;
    has_cached_window_ = true;
    dirty_ = true;
    return true;
}

bool TimelineController::is_flamegraph_buffer_locked() const noexcept {
    return view_.valid() && (buffer_is_flamegraph_only_ || detect_flamegraph_only_packet(view_.header));
}

bool TimelineController::is_flamegraph_active_locked() const noexcept {
    if (view_mode_ == proto::kViewModeFlamegraph) {
        return true;
    }
    return is_flamegraph_buffer_locked();
}

float TimelineController::compute_sched_strip_height_locked() const noexcept {
    if (sched_cpu_rows_ == 0u) {
        return 0.0f;
    }
    const float row_h = kSchedRowHeightDp * density_;
    return static_cast<float>(sched_cpu_rows_) * row_h + kSchedStripBottomGapDp * density_;
}

int TimelineController::sched_row_for_cpu_locked(std::int32_t cpu) const noexcept {
    if (sched_cpu_rows_ == 0u) {
        return -1;
    }
    for (std::uint32_t i = 0; i < sched_cpu_rows_; ++i) {
        if (sched_cpu_ids_[i] == cpu) {
            return static_cast<int>(i);
        }
    }
    return static_cast<int>(static_cast<std::uint32_t>(std::max(0, cpu)) % sched_cpu_rows_);
}

void TimelineController::rebuild_layout_locked() {
    track_layouts_.clear();
    slice_id_to_index_.clear();
    sched_cpu_rows_ = 0u;
    sched_strip_h_ = 0.0f;
    total_content_h_ = 0.0f;
    total_track_count_ = 0u;
    flame_content_h_ = 0.0f;

    if (!view_.valid()) {
        return;
    }

    // Track flamegraph vertical span for proper scrolling & clamping.
    if (view_.header.flame_count > 0u) {
        std::uint16_t max_depth = 0u;
        for (std::uint32_t i = 0; i < view_.header.flame_count; ++i) {
            if (view_.flames[i].depth > max_depth) {
                max_depth = view_.flames[i].depth;
            }
        }
        flame_content_h_ = static_cast<float>(static_cast<std::uint32_t>(max_depth) + 1u) * (kSliceRowHeightDp * density_);
    }

    // Skip timeline track/sched layout work for lean flamegraph-only packets.
    if (buffer_is_flamegraph_only_) {
        return;
    }

    // Collect distinct CPU indices (up to kMaxSchedCpuRows) for the dedicated CPU sched strip.
    if (view_.header.sched_count > 0u) {
        std::array<std::int32_t, kMaxSchedCpuRows> cpus{};
        std::uint32_t cpu_cnt = 0u;
        const std::uint32_t scan_limit = std::min<std::uint32_t>(view_.header.sched_count, 20000u);
        for (std::uint32_t i = 0; i < scan_limit; ++i) {
            const std::int32_t cpu = view_.scheds[i].cpu;
            if (cpu < 0) continue;
            bool exists = false;
            for (std::uint32_t j = 0; j < cpu_cnt; ++j) {
                if (cpus[j] == cpu) {
                    exists = true;
                    break;
                }
            }
            if (!exists) {
                if (cpu_cnt < kMaxSchedCpuRows) {
                    cpus[cpu_cnt++] = cpu;
                } else {
                    std::uint32_t max_idx = 0u;
                    for (std::uint32_t j = 1; j < kMaxSchedCpuRows; ++j) {
                        if (cpus[j] > cpus[max_idx]) max_idx = j;
                    }
                    if (cpu < cpus[max_idx]) {
                        cpus[max_idx] = cpu;
                    }
                }
            }
        }
        if (cpu_cnt > 0u) {
            std::sort(cpus.begin(), cpus.begin() + cpu_cnt);
            sched_cpu_ids_ = cpus;
            sched_cpu_rows_ = cpu_cnt;
            sched_strip_h_ = compute_sched_strip_height_locked();
        }
    }

    const std::uint32_t tc = view_.header.track_count;
    total_track_count_ = std::max(view_.header.total_track_count, tc);
    track_layouts_.reserve(tc);
    std::vector<std::uint16_t> max_depths(tc, 1u);

    const std::uint32_t sc = view_.header.slice_count;
    slice_id_to_index_.reserve(sc);
    for (std::uint32_t i = 0; i < sc; ++i) {
        const auto& sl = view_.slices[i];
        slice_id_to_index_.emplace(sl.slice_id, i);
        if (sl.track_index < tc) {
            const auto d = static_cast<std::uint16_t>(std::min<std::uint32_t>(16u, static_cast<std::uint32_t>(sl.depth) + 1u));
            if (d > max_depths[sl.track_index]) {
                max_depths[sl.track_index] = d;
            }
        }
    }

    float y = 0.0f;
    const float row_h = kSliceRowHeightDp * density_;
    const float min_h = kMinTrackHeightDp * density_;
    const float counter_h = kCounterTrackHeightDp * density_;
    const float gap = 4.0f * density_;

    for (std::uint32_t t = 0; t < tc; ++t) {
        const auto& tr = view_.tracks[t];
        TrackLayout lay{};
        lay.track_index = t;
        lay.track_id = tr.track_id;
        lay.kind = tr.kind;
        const float world_y = (std::isfinite(tr.y_offset) && tr.y_offset >= 0.0f) ? tr.y_offset : 0.0f;
        lay.y_top = (world_y > y) ? world_y : y;
        lay.max_depth = max_depths[t];
        if (tr.kind == proto::kTrackKindCounter) {
            lay.height = counter_h;
        } else {
            lay.height = std::max(min_h, static_cast<float>(lay.max_depth) * row_h + 6.0f * density_);
        }
        track_layouts_.push_back(lay);
        y = lay.y_top + lay.height + gap;
    }

    const float header_total_h =
        (std::isfinite(view_.header.total_content_height_px) && view_.header.total_content_height_px > 0.0f)
            ? view_.header.total_content_height_px
            : 0.0f;
    // Ensure vertical scroll range reflects ALL tracks in the trace/filter, never just the 60 uploaded.
    const float count_floor_h = static_cast<float>(total_track_count_) * (min_h + gap);
    total_content_h_ = std::max({ y, header_total_h, count_floor_h });
}

void TimelineController::clamp_horizontal_view_locked() noexcept {
    if (!has_timeline_bounds_) {
        return;
    }
    const std::int64_t trace_span = std::max(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const std::int64_t span = std::clamp(view_end_ns_ - view_start_ns_, kMinZoomSpanNs, trace_span);
    if (view_start_ns_ < trace_start_ns_) {
        view_start_ns_ = trace_start_ns_;
    }
    view_end_ns_ = view_start_ns_ + span;
    if (view_end_ns_ > trace_end_ns_) {
        view_end_ns_ = trace_end_ns_;
        view_start_ns_ = std::max(trace_start_ns_, view_end_ns_ - span);
    }
}

float TimelineController::max_vertical_scroll_locked() const noexcept {
    const bool flame_mode = is_flamegraph_active_locked();
    const float content_viewport_h = flame_mode
        ? std::max(1.0f, viewport_h_ - ruler_h_)
        : std::max(1.0f, viewport_h_ - ruler_h_ - jank_strip_h_ - sched_strip_h_);
    const float active_content_h = flame_mode ? flame_content_h_ : total_content_h_;
    return std::max(0.0f, active_content_h - content_viewport_h);
}

void TimelineController::clamp_vertical_scroll_locked() noexcept {
    const float max_scroll = max_vertical_scroll_locked();
    if (!std::isfinite(scroll_y_)) {
        scroll_y_ = 0.0f;
    }
    scroll_y_ = std::clamp(scroll_y_, 0.0f, max_scroll);
}

void TimelineController::clamp_view_locked() noexcept {
    clamp_horizontal_view_locked();
    clamp_vertical_scroll_locked();
}

float TimelineController::time_to_x_locked(std::int64_t ts_ns) const noexcept {
    const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
    const std::int64_t span = std::max<std::int64_t>(1, view_end_ns_ - view_start_ns_);
    const double rel = static_cast<double>(ts_ns - view_start_ns_) / static_cast<double>(span);
    return header_w_ + static_cast<float>(rel * static_cast<double>(chart_w));
}

std::int64_t TimelineController::x_to_time_locked(float x_px) const noexcept {
    const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
    const double norm = static_cast<double>(x_px - header_w_) / static_cast<double>(chart_w);
    const std::int64_t span = std::max<std::int64_t>(1, view_end_ns_ - view_start_ns_);
    return view_start_ns_ + static_cast<std::int64_t>(norm * static_cast<double>(span));
}

bool TimelineController::on_scroll(float dx_px, float dy_px) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) {
        return false;
    }
    if (!std::isfinite(dx_px) || !std::isfinite(dy_px)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    flinging_ = false;
    focusing_ = false;
    if (!is_flamegraph_active_locked()) {
        const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
        const std::int64_t span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
        const auto dt_ns = static_cast<std::int64_t>(
            (static_cast<double>(dx_px) / static_cast<double>(chart_w)) * static_cast<double>(span)
        );
        const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
        view_start_ns_ = std::clamp(view_start_ns_ + dt_ns, trace_start_ns_, max_start);
        view_end_ns_ = view_start_ns_ + span;
    }
    scroll_y_ += dy_px;
    clamp_vertical_scroll_locked();
    dirty_ = true;
    return true;
}

bool TimelineController::on_pan(float dx_px, float dy_px) noexcept {
    // Raw pointer delta: positive dx drags content right (earlier time), positive dy drags content down.
    return on_scroll(-dx_px, -dy_px);
}

bool TimelineController::on_pinch_zoom(float focal_x_px, float scale_factor) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) {
        return false;
    }
    if (scale_factor <= 0.01f || !std::isfinite(scale_factor)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (is_flamegraph_active_locked()) {
        return false;
    }
    flinging_ = false;
    focusing_ = false;
    const std::int64_t focal_ts = x_to_time_locked(focal_x_px);
    const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
    const double norm = std::clamp(static_cast<double>(focal_x_px - header_w_) / static_cast<double>(chart_w), 0.0, 1.0);
    const std::int64_t cur_span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
    const std::int64_t trace_span = std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const auto new_span = std::clamp(
        static_cast<std::int64_t>(static_cast<double>(cur_span) / static_cast<double>(scale_factor)),
        kMinZoomSpanNs,
        trace_span
    );
    view_start_ns_ = focal_ts - static_cast<std::int64_t>(norm * static_cast<double>(new_span));
    view_end_ns_ = view_start_ns_ + new_span;
    clamp_horizontal_view_locked();
    dirty_ = true;
    return true;
}

bool TimelineController::on_fling(float velocity_x_px_s, float velocity_y_px_s) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) {
        return false;
    }
    if (!std::isfinite(velocity_x_px_s) || !std::isfinite(velocity_y_px_s)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    focusing_ = false;
    vel_x_px_s_ = is_flamegraph_active_locked() ? 0.0f : std::clamp(velocity_x_px_s, -12000.0f, 12000.0f);
    vel_y_px_s_ = std::clamp(velocity_y_px_s, -12000.0f, 12000.0f);
    flinging_ = (std::fabs(vel_x_px_s_) > 40.0f || std::fabs(vel_y_px_s_) > 40.0f);
    if (flinging_) {
        dirty_ = true;
    }
    return flinging_;
}

bool TimelineController::step_physics(float dt_sec) noexcept {
    const float dt = std::clamp(dt_sec, 0.001f, 0.05f);
    const bool locked = input_locked_.load(std::memory_order_acquire);
    std::lock_guard<std::mutex> lock(mutex_);
    bool animating = false;

    if (focusing_) {
        focus_progress_ = std::min(1.0f, focus_progress_ + dt * 4.5f);
        const float u = 1.0f - focus_progress_;
        const float t = 1.0f - u * u * u;
        view_start_ns_ = focus_from_start_ + static_cast<std::int64_t>(static_cast<double>(focus_to_start_ - focus_from_start_) * t);
        view_end_ns_ = focus_from_end_ + static_cast<std::int64_t>(static_cast<double>(focus_to_end_ - focus_from_end_) * t);
        scroll_y_ = focus_from_y_ + (focus_to_y_ - focus_from_y_) * t;
        clamp_view_locked();
        dirty_ = true;
        if (focus_progress_ >= 1.0f) {
            focusing_ = false;
        } else {
            animating = true;
        }
    }

    if (locked) {
        flinging_ = false;
        vel_x_px_s_ = 0.0f;
        vel_y_px_s_ = 0.0f;
        return animating;
    }

    if (flinging_) {
        const std::int64_t prev_start = view_start_ns_;
        if (!is_flamegraph_active_locked()) {
            const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
            const std::int64_t span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
            const float dx = -vel_x_px_s_ * dt;
            const auto dt_ns = static_cast<std::int64_t>(
                (static_cast<double>(dx) / static_cast<double>(chart_w)) * static_cast<double>(span)
            );
            const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
            view_start_ns_ = std::clamp(view_start_ns_ + dt_ns, trace_start_ns_, max_start);
            view_end_ns_ = view_start_ns_ + span;
            if (view_start_ns_ == prev_start &&
                ((vel_x_px_s_ > 0.0f && view_start_ns_ <= trace_start_ns_) ||
                 (vel_x_px_s_ < 0.0f && view_start_ns_ >= max_start))) {
                vel_x_px_s_ = 0.0f;
            }
        } else {
            vel_x_px_s_ = 0.0f;
        }

        const float prev_scroll_y = scroll_y_;
        const float max_scroll = max_vertical_scroll_locked();
        scroll_y_ = std::clamp(scroll_y_ - vel_y_px_s_ * dt, 0.0f, max_scroll);
        if (std::fabs(scroll_y_ - prev_scroll_y) < 0.001f &&
            ((vel_y_px_s_ > 0.0f && scroll_y_ <= 0.0f) ||
             (vel_y_px_s_ < 0.0f && scroll_y_ >= max_scroll))) {
            vel_y_px_s_ = 0.0f;
        }

        const float decay = std::exp(-5.5f * dt);
        vel_x_px_s_ *= decay;
        vel_y_px_s_ *= decay;
        dirty_ = true;

        if (std::fabs(vel_x_px_s_) < 18.0f && std::fabs(vel_y_px_s_) < 18.0f) {
            flinging_ = false;
            vel_x_px_s_ = 0.0f;
            vel_y_px_s_ = 0.0f;
        } else {
            animating = true;
        }
    }

    return animating;
}

void TimelineController::start_area_select(float x_px, float y_px) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (is_flamegraph_active_locked()) {
        return;
    }
    area_active_ = true;
    area_dragging_ = true;
    area_x0_ = x_px;
    area_x1_ = x_px;
    area_y0_ = y_px;
    area_y1_ = y_px;
    dirty_ = true;
}

void TimelineController::update_area_select(float x_px, float y_px) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (!area_dragging_) return;
    area_x1_ = x_px;
    area_y1_ = y_px;
    dirty_ = true;
}

void TimelineController::finish_area_select() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    area_dragging_ = false;
    if (std::fabs(area_x1_ - area_x0_) < 6.0f) {
        area_active_ = false;
    }
    dirty_ = true;
}

void TimelineController::clear_area_select() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    area_active_ = false;
    area_dragging_ = false;
    dirty_ = true;
}

void TimelineController::focus_range(std::int64_t ts_start_ns, std::int64_t ts_end_ns, std::int64_t track_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (ts_end_ns <= ts_start_ns) {
        return;
    }
    if (!has_timeline_bounds_) {
        trace_start_ns_ = ts_start_ns;
        trace_end_ns_ = std::max(ts_start_ns + kMinZoomSpanNs, ts_end_ns);
        has_timeline_bounds_ = true;
    }
    flinging_ = false;
    vel_x_px_s_ = 0.0f;
    vel_y_px_s_ = 0.0f;
    focusing_ = true;
    focus_progress_ = 0.0f;
    focus_from_start_ = view_start_ns_;
    focus_from_end_ = view_end_ns_;
    focus_to_start_ = std::max(trace_start_ns_, ts_start_ns);
    focus_to_end_ = std::min(trace_end_ns_, std::max(focus_to_start_ + kMinZoomSpanNs, ts_end_ns));
    focus_from_y_ = scroll_y_;
    focus_to_y_ = scroll_y_;
    if (track_id >= 0) {
        for (const auto& lay : track_layouts_) {
            if (lay.track_id == track_id) {
                focus_to_y_ = std::clamp(lay.y_top - 24.0f * density_, 0.0f, max_vertical_scroll_locked());
                break;
            }
        }
    }
    dirty_ = true;
}

HitResult TimelineController::hit_test(float x_px, float y_px) const {
    HitResult res{};
    std::lock_guard<std::mutex> lock(mutex_);
    if (!view_.valid() || y_px < ruler_h_ || y_px > viewport_h_ || x_px < 0.0f || x_px > viewport_w_) {
        return res;
    }
    res.ts_ns = x_to_time_locked(x_px);

    if (is_flamegraph_active_locked()) {
        const float top = ruler_h_ + 4.0f * density_;
        const float row_h = kSliceRowHeightDp * density_;
        for (std::uint32_t i = 0; i < view_.header.flame_count; ++i) {
            const auto& f = view_.flames[i];
            const float rx = f.x_start * viewport_w_;
            const float rw = f.x_width * viewport_w_;
            const float ry = top + static_cast<float>(f.depth) * row_h - scroll_y_;
            if (ry + row_h < ruler_h_ || ry > viewport_h_) continue;
            if (x_px >= rx && x_px <= rx + rw && y_px >= ry && y_px <= ry + row_h) {
                res.item_type = proto::kHitFlame;
                res.item_id = static_cast<std::int64_t>(i);
                return res;
            }
        }
        return res;
    }

    // Jank strip hit test.
    if (y_px >= ruler_h_ && y_px <= ruler_h_ + jank_strip_h_) {
        if (x_px < header_w_) {
            return res;
        }
        for (std::uint32_t i = 0; i < view_.header.jank_count; ++i) {
            const auto& j = view_.janks[i];
            const float x0 = time_to_x_locked(j.ts_start_ns);
            const float x1 = std::max(x0 + 6.0f * density_, time_to_x_locked(j.ts_start_ns + std::max<std::int64_t>(0, j.dur_ns)));
            if (x_px >= x0 && x_px <= x1) {
                res.item_type = proto::kHitJank;
                res.item_id = static_cast<std::int64_t>(i);
                res.ts_ns = j.ts_start_ns;
                return res;
            }
        }
        return res;
    }

    const float content_top = ruler_h_ + jank_strip_h_;
    const float tracks_top = content_top + sched_strip_h_;

    // Dedicated CPU sched strip hit test.
    if (sched_strip_h_ > 0.0f && y_px >= content_top && y_px < tracks_top) {
        if (x_px < header_w_) {
            return res;
        }
        const float sched_row_h = kSchedRowHeightDp * density_;
        const int hit_row = static_cast<int>((y_px - content_top) / sched_row_h);
        if (hit_row >= 0 && static_cast<std::uint32_t>(hit_row) < sched_cpu_rows_) {
            const std::int32_t hit_cpu = sched_cpu_ids_[static_cast<std::size_t>(hit_row)];
            const std::uint32_t limit = std::min<std::uint32_t>(view_.header.sched_count, 20000u);
            for (std::uint32_t i = 0; i < limit; ++i) {
                const auto& sh = view_.scheds[i];
                if (sh.cpu != hit_cpu) continue;
                const float x0 = time_to_x_locked(sh.ts_start_ns);
                const float x1 = std::max(x0 + 3.0f * density_, time_to_x_locked(sh.ts_start_ns + std::max<std::int64_t>(0, sh.dur_ns)));
                if (x_px >= x0 && x_px <= x1) {
                    res.item_type = proto::kHitSched;
                    res.item_id = static_cast<std::int64_t>(sh.utid);
                    res.track_id = -(1000LL + static_cast<std::int64_t>(hit_cpu));
                    res.ts_ns = sh.ts_start_ns;
                    return res;
                }
            }
        }
        return res;
    }

    const float local_y = (y_px - tracks_top) + scroll_y_;
    const float row_h = kSliceRowHeightDp * density_;

    // Track header column.
    if (x_px < header_w_) {
        for (const auto& lay : track_layouts_) {
            if (local_y >= lay.y_top && local_y <= lay.y_top + lay.height) {
                res.item_type = proto::kHitTrackHeader;
                res.item_id = lay.track_id;
                res.track_id = lay.track_id;
                return res;
            }
        }
        return res;
    }

    // Slices (prefer deepest / narrowest match).
    std::int64_t best_dur = INT64_MAX;
    const float touch_min_w = 4.0f * density_;
    for (std::uint32_t i = 0; i < view_.header.slice_count; ++i) {
        const auto& sl = view_.slices[i];
        if (sl.track_index >= track_layouts_.size()) continue;
        const auto& lay = track_layouts_[sl.track_index];
        const float sy = lay.y_top + 2.0f * density_ + static_cast<float>(sl.depth) * row_h;
        if (local_y < sy || local_y > sy + row_h) continue;
        const float x0 = time_to_x_locked(sl.ts_start_ns);
        const float x1 = std::max(x0 + touch_min_w, time_to_x_locked(sl.ts_start_ns + std::max<std::int64_t>(0, sl.dur_ns)));
        if (x_px >= x0 && x_px <= x1 && sl.dur_ns <= best_dur) {
            best_dur = sl.dur_ns;
            res.item_type = proto::kHitSlice;
            res.item_id = sl.slice_id;
            res.track_id = lay.track_id;
            res.ts_ns = sl.ts_start_ns;
        }
    }
    return res;
}

void TimelineController::trim_memory(int level) {
    if (level < 40) {
        return;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    scratch_x0_.clear();
    scratch_x0_.shrink_to_fit();
    scratch_x1_.clear();
    scratch_x1_.shrink_to_fit();
    scratch_visible_.clear();
    scratch_visible_.shrink_to_fit();
    slice_id_to_index_.clear();
}

void TimelineController::emit_line(
    float x0, float y0,
    float x1, float y1,
    std::uint32_t color_abgr,
    std::uint32_t flags,
    std::vector<GpuLineVertex>& out
) const {
    out.push_back(GpuLineVertex{ x0, y0, color_abgr, flags, 0.0f, 0.0f });
    out.push_back(GpuLineVertex{ x1, y1, color_abgr, flags, 0.0f, 0.0f });
}

void TimelineController::emit_text(
    const font::AtlasData& atlas,
    std::string_view text,
    float x,
    float y,
    float max_w,
    float glyph_h,
    std::uint32_t color_abgr,
    std::vector<GpuGlyphInstance>& out
) const {
    if (text.empty() || max_w < glyph_h * 0.8f) {
        return;
    }
    float cursor_x = x;
    const float limit_x = x + max_w;
    for (char ch : text) {
        const auto& gm = font::glyph_for_char(atlas, ch);
        const float adv = gm.advance * glyph_h;
        if (cursor_x + adv > limit_x) {
            break;
        }
        if (ch != ' ') {
            out.push_back(GpuGlyphInstance{
                cursor_x, y,
                glyph_h * 0.78f, glyph_h,
                gm.u0, gm.v0, gm.u1, gm.v1,
                color_abgr, 0u
            });
        }
        cursor_x += adv;
    }
}

void TimelineController::build_frame_geometry(
    const font::AtlasData& atlas,
    bool thermal_throttle,
    FrameGeometry& out
) {
    out.rects.clear();
    out.lines.clear();
    out.glyphs.clear();
    out.input_slice_count = 0;
    out.visible_slice_count = 0;
    out.coalesced_slice_count = 0;

    std::lock_guard<std::mutex> lock(mutex_);

    const std::uint32_t bg_ruler = proto::argb_to_abgr(0xFF111827u);
    const std::uint32_t bg_header = proto::argb_to_abgr(0xFF0F172Au);
    const std::uint32_t bg_sched_even = proto::argb_to_abgr(0xFF0D1422u);
    const std::uint32_t bg_sched_odd = proto::argb_to_abgr(0xFF111A2Bu);
    const std::uint32_t bg_track_even = proto::argb_to_abgr(0xFF0B111Au);
    const std::uint32_t bg_track_odd = proto::argb_to_abgr(0xFF0E1520u);
    const std::uint32_t line_grid = proto::argb_to_abgr(0x40334155u);
    const std::uint32_t line_border = proto::argb_to_abgr(0xAA334155u);
    const std::uint32_t text_primary = proto::argb_to_abgr(0xFFF1F5F9u);
    const std::uint32_t text_muted = proto::argb_to_abgr(0xFF94A3B8u);
    const std::uint32_t text_dark = proto::argb_to_abgr(0xFF0B0F19u);
    const std::uint32_t color_jank = proto::argb_to_abgr(0xFFEF4444u);
    const std::uint32_t color_jank_text = proto::argb_to_abgr(0xFFFCA5A5u);
    const std::uint32_t color_select = proto::argb_to_abgr(0x4438BDF8u);
    const std::uint32_t color_select_edge = proto::argb_to_abgr(0xFF38BDF8u);
    const std::uint32_t color_flow = proto::argb_to_abgr(0xCC22D3EEu);
    const float glyph_h = 11.5f * density_;
    const float row_h = kSliceRowHeightDp * density_;
    const float lod_px = thermal_throttle ? 2.25f : 1.5f;

    // Flamegraph mode (explicit mode OR lean flamegraph-only buffer).
    if (is_flamegraph_active_locked()) {
        const float top = ruler_h_ + 4.0f * density_;
        if (view_.valid() && view_.header.flame_count > 0u) {
            for (std::uint32_t i = 0; i < view_.header.flame_count; ++i) {
                const auto& f = view_.flames[i];
                const float x = f.x_start * viewport_w_;
                const float w = f.x_width * viewport_w_;
                float y = top + static_cast<float>(f.depth) * row_h - scroll_y_;
                float h = row_h - 1.5f * density_;
                if (w < 1.0f || !clip_vertical_rect(y, h, ruler_h_, viewport_h_)) continue;
                const bool selected = (selected_type_ == proto::kHitFlame && selected_id_ == static_cast<std::int64_t>(i));
                const bool matched = (f.flags & proto::kFlameFlagMatchedSearch) != 0u;
                std::uint32_t flags = (1u << 4);
                if (selected) flags |= (1u << 2);
                if (matched) flags |= (1u << 0);
                out.rects.push_back(cull::GpuRectInstance{
                    x, y, std::max(1.5f, w - 1.0f), h,
                    proto::argb_to_abgr(f.color_rgba), flags, 2.0f, selected ? 2.0f : 0.0f
                });
                if (w > 24.0f * density_ && h >= glyph_h * 0.8f) {
                    const auto label = view_.lookup_string(f.name_offset, f.name_len);
                    emit_text(atlas, label, x + 4.0f * density_, y + (h - glyph_h) * 0.42f, w - 8.0f * density_, glyph_h * 0.90f, text_dark, out.glyphs);
                }
                ++out.visible_slice_count;
            }
        } else {
            emit_text(
                atlas,
                view_.valid() ? "NO FLAMEGRAPH SAMPLES FOR CURRENT FILTER" : "NO TRACE LOADED - OPEN .PERFETTO-TRACE",
                16.0f * density_,
                ruler_h_ + 28.0f * density_,
                viewport_w_ - 32.0f * density_,
                glyph_h,
                text_muted,
                out.glyphs
            );
        }

        // Pinned flamegraph header drawn last so scrolled bars never bleed over it.
        out.rects.push_back(cull::GpuRectInstance{ 0.0f, 0.0f, viewport_w_, ruler_h_, bg_ruler, 0u, 0.0f, 0.0f });
        emit_line(0.0f, ruler_h_, viewport_w_, ruler_h_, line_border, 0u, out.lines);
        if (view_.valid() && view_.header.flame_count > 0u) {
            char header_buf[64];
            const int hn = std::snprintf(header_buf, sizeof(header_buf), "FLAMEGRAPH (%u)", view_.header.flame_count);
            const std::string_view hdr_lbl = (hn > 0)
                ? std::string_view(header_buf, static_cast<std::size_t>(std::min(hn, static_cast<int>(sizeof(header_buf) - 1))))
                : std::string_view("FLAMEGRAPH");
            emit_text(atlas, hdr_lbl, 12.0f * density_, (ruler_h_ - glyph_h) * 0.5f, viewport_w_ - 24.0f * density_, glyph_h, text_primary, out.glyphs);
        } else {
            emit_text(atlas, "FLAMEGRAPH", 12.0f * density_, (ruler_h_ - glyph_h) * 0.5f, viewport_w_ - 24.0f * density_, glyph_h, text_primary, out.glyphs);
        }
        return;
    }

    const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
    const float content_top = ruler_h_ + jank_strip_h_;
    const float tracks_top = content_top + sched_strip_h_;
    const std::int64_t span_ns = std::max<std::int64_t>(1, view_end_ns_ - view_start_ns_);
    const int tick_count = std::clamp(static_cast<int>(chart_w / (96.0f * density_)), 3, 12);

    const bool has_any_timeline_data =
        view_.valid() && (
            view_.header.track_count > 0u ||
            view_.header.slice_count > 0u ||
            view_.header.sched_count > 0u ||
            view_.header.jank_count > 0u
        );

    if (has_any_timeline_data) {
        // Track lane backgrounds (clipped cleanly to [tracks_top, viewport_h_]).
        for (const auto& lay : track_layouts_) {
            float sy = tracks_top + lay.y_top - scroll_y_;
            float sh = lay.height;
            const float divider_y = sy + sh;
            if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;
            const std::uint32_t lane_col = (lay.track_index & 1u) ? bg_track_odd : bg_track_even;
            out.rects.push_back(cull::GpuRectInstance{ header_w_, sy, chart_w, sh, lane_col, 0u, 0.0f, 0.0f });
            if (divider_y >= tracks_top && divider_y <= viewport_h_) {
                emit_line(0.0f, divider_y, viewport_w_, divider_y, line_grid, 0u, out.lines);
            }
        }

        // Vertical grid lines behind slices.
        for (int t = 0; t <= tick_count; ++t) {
            const float tx = header_w_ + (chart_w * static_cast<float>(t)) / static_cast<float>(tick_count);
            emit_line(tx, tracks_top, tx, viewport_h_, line_grid, 0u, out.lines);
        }

        // Thread states as thin bottom ribbons on thread tracks.
        const std::uint32_t state_cnt = view_.header.state_count;
        for (std::uint32_t i = 0; i < state_cnt && i < 20000u; ++i) {
            const auto& st = view_.states[i];
            const float x0 = time_to_x_locked(st.ts_start_ns);
            const float x1 = time_to_x_locked(st.ts_start_ns + std::max<std::int64_t>(0, st.dur_ns));
            if (x1 < header_w_ || x0 > viewport_w_ || (x1 - x0) < 0.75f) continue;
            for (const auto& lay : track_layouts_) {
                if (lay.kind != proto::kTrackKindCounter && view_.tracks[lay.track_index].utid == st.utid) {
                    float sy = tracks_top + lay.y_top - scroll_y_ + lay.height - 4.0f * density_;
                    float sh = 3.5f * density_;
                    if (clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) {
                        const float cx0 = std::max(header_w_, x0);
                        const float cx1 = std::min(viewport_w_, x1);
                        out.rects.push_back(cull::GpuRectInstance{
                            cx0, sy, std::max(1.0f, cx1 - cx0), sh,
                            thread_state_color_abgr(st.state_code), 0u, 0.0f, 0.0f
                        });
                    }
                    break;
                }
            }
        }

        // SIMD 4-wide horizontal frustum culling + LOD coalescing for slices.
        const std::uint32_t sc = view_.header.slice_count;
        out.input_slice_count = sc;
        if (sc > 0) {
            scratch_x0_.resize(sc);
            scratch_x1_.resize(sc);
            for (std::uint32_t i = 0; i < sc; ++i) {
                const auto& sl = view_.slices[i];
                scratch_x0_[i] = time_to_x_locked(sl.ts_start_ns);
                scratch_x1_[i] = time_to_x_locked(sl.ts_start_ns + std::max<std::int64_t>(0, sl.dur_ns));
            }

            cull::cull_intervals_x(
                scratch_x0_.data(),
                scratch_x1_.data(),
                sc,
                header_w_,
                viewport_w_,
                scratch_visible_
            );

            cull::CoalesceKeyBucket bucket{};
            for (std::uint32_t idx : scratch_visible_) {
                const auto& sl = view_.slices[idx];
                if (sl.track_index >= track_layouts_.size()) continue;
                const auto& lay = track_layouts_[sl.track_index];
                float sy = tracks_top + lay.y_top - scroll_y_ + 2.0f * density_ + static_cast<float>(sl.depth) * row_h;
                float sh = row_h - 1.5f * density_;
                if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;

                const float raw_x0 = scratch_x0_[idx];
                const float raw_x1 = scratch_x1_[idx];
                const float clipped_x0 = std::max(header_w_, raw_x0);
                const float clipped_x1 = std::min(viewport_w_, std::max(raw_x0 + 1.0f, raw_x1));
                const float w = clipped_x1 - clipped_x0;

                const bool selected = (selected_type_ == proto::kHitSlice && selected_id_ == sl.slice_id) ||
                                      (search_slice_id_ >= 0 && search_slice_id_ == sl.slice_id);
                const bool is_instant = (sl.flags & proto::kSliceFlagInstant) != 0u;
                std::uint32_t gpu_flags = 0u;
                if (sl.flags & proto::kSliceFlagJank) gpu_flags |= (1u << 0);
                if (sl.flags & proto::kSliceFlagError) gpu_flags |= (1u << 1);
                if (selected) gpu_flags |= (1u << 2);
                if (is_instant) gpu_flags |= (1u << 5);

                const std::uint32_t col = proto::argb_to_abgr(sl.color_rgba);

                if (!selected && !is_instant && w < lod_px) {
                    const std::uint64_t rkey = (static_cast<std::uint64_t>(sl.track_index) << 16) | sl.depth;
                    if (bucket.active && bucket.row_key == rkey && std::fabs(clipped_x0 - bucket.x1) <= 2.5f) {
                        bucket.x0 = std::min(bucket.x0, clipped_x0);
                        bucket.x1 = std::max(bucket.x1, clipped_x1);
                        bucket.flags |= gpu_flags;
                        ++bucket.count;
                        continue;
                    }
                    cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
                    bucket.active = true;
                    bucket.row_key = rkey;
                    bucket.x0 = clipped_x0;
                    bucket.x1 = clipped_x1;
                    bucket.y = sy;
                    bucket.h = sh;
                    bucket.color_abgr = col;
                    bucket.flags = gpu_flags;
                    bucket.count = 1u;
                    continue;
                }

                cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
                out.rects.push_back(cull::GpuRectInstance{
                    clipped_x0,
                    sy,
                    is_instant ? row_h * 0.5f : std::max(1.5f, w),
                    sh,
                    col,
                    gpu_flags,
                    is_instant ? 0.0f : 2.0f * density_,
                    selected ? 2.0f * density_ : 0.0f
                });

                if (!is_instant && w > 28.0f * density_ && sh >= glyph_h * 0.78f) {
                    const auto name = view_.lookup_string(sl.name_offset, sl.name_len);
                    emit_text(atlas, name, clipped_x0 + 4.0f * density_, sy + (sh - glyph_h) * 0.36f, w - 8.0f * density_, glyph_h * 0.88f, text_dark, out.glyphs);
                }
                ++out.visible_slice_count;
            }
            cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
        }

        // Counter step/area sparklines per counter track.
        if (view_.header.counter_count > 0) {
            std::unordered_map<std::uint32_t, std::pair<double, double>> min_max;
            for (std::uint32_t i = 0; i < view_.header.counter_count; ++i) {
                const auto& cp = view_.counters[i];
                auto it = min_max.find(cp.track_index);
                if (it == min_max.end()) {
                    min_max.emplace(cp.track_index, std::make_pair(cp.value, cp.value));
                } else {
                    it->second.first = std::min(it->second.first, cp.value);
                    it->second.second = std::max(it->second.second, cp.value);
                }
            }
            std::unordered_map<std::uint32_t, std::pair<float, float>> prev_pt;
            const std::uint32_t counter_col = proto::argb_to_abgr(0xFF38BDF8u);
            const std::uint32_t counter_fill = proto::argb_to_abgr(0x4438BDF8u);
            for (std::uint32_t i = 0; i < view_.header.counter_count; ++i) {
                const auto& cp = view_.counters[i];
                if (cp.track_index >= track_layouts_.size()) continue;
                const auto& lay = track_layouts_[cp.track_index];
                const float sy = tracks_top + lay.y_top - scroll_y_;
                if (sy + lay.height < tracks_top || sy > viewport_h_) continue;
                const auto [vmin, vmax] = min_max[cp.track_index];
                const double norm = (vmax > vmin) ? (cp.value - vmin) / (vmax - vmin) : 0.5;
                const float px = time_to_x_locked(cp.ts_ns);
                const float py = sy + lay.height - 6.0f * density_ - static_cast<float>(norm) * (lay.height - 14.0f * density_);
                auto pit = prev_pt.find(cp.track_index);
                if (pit != prev_pt.end()) {
                    const float ox = std::clamp(pit->second.first, header_w_, viewport_w_);
                    const float cx = std::clamp(px, header_w_, viewport_w_);
                    if (cx > ox) {
                        float fill_y = pit->second.second;
                        float fill_h = (sy + lay.height - 4.0f * density_) - pit->second.second;
                        if (clip_vertical_rect(fill_y, fill_h, tracks_top, viewport_h_)) {
                            out.rects.push_back(cull::GpuRectInstance{
                                ox, fill_y, cx - ox, fill_h, counter_fill, 0u, 0.0f, 0.0f
                            });
                        }
                        if (pit->second.second >= tracks_top && pit->second.second <= viewport_h_) {
                            emit_line(ox, pit->second.second, cx, pit->second.second, counter_col, 0u, out.lines);
                        }
                        const float vy0 = std::clamp(pit->second.second, tracks_top, viewport_h_);
                        const float vy1 = std::clamp(py, tracks_top, viewport_h_);
                        if (vy1 != vy0) {
                            emit_line(cx, vy0, cx, vy1, counter_col, 0u, out.lines);
                        }
                    }
                }
                prev_pt[cp.track_index] = std::make_pair(px, py);
            }
        }

        // Smooth cubic Bezier flow connector arrows between visible slices.
        if (view_.header.flow_count > 0 && !slice_id_to_index_.empty()) {
            const int segs = thermal_throttle ? 6 : 12;
            const std::uint32_t max_flows = std::min<std::uint32_t>(view_.header.flow_count, thermal_throttle ? 128u : 512u);
            for (std::uint32_t f = 0; f < max_flows; ++f) {
                const auto& edge = view_.flows[f];
                auto it_out = slice_id_to_index_.find(edge.slice_out);
                auto it_in = slice_id_to_index_.find(edge.slice_in);
                if (it_out == slice_id_to_index_.end() || it_in == slice_id_to_index_.end()) continue;
                const auto& s_out = view_.slices[it_out->second];
                const auto& s_in = view_.slices[it_in->second];
                if (s_out.track_index >= track_layouts_.size() || s_in.track_index >= track_layouts_.size()) continue;
                const auto& l_out = track_layouts_[s_out.track_index];
                const auto& l_in = track_layouts_[s_in.track_index];

                const float p0x = time_to_x_locked(s_out.ts_start_ns + s_out.dur_ns);
                const float p0y = tracks_top + l_out.y_top - scroll_y_ + (static_cast<float>(s_out.depth) + 0.5f) * row_h;
                const float p3x = time_to_x_locked(s_in.ts_start_ns);
                const float p3y = tracks_top + l_in.y_top - scroll_y_ + (static_cast<float>(s_in.depth) + 0.5f) * row_h;
                if ((p0x < header_w_ && p3x < header_w_) || (p0x > viewport_w_ && p3x > viewport_w_)) continue;
                if ((p0y < tracks_top && p3y < tracks_top) || (p0y > viewport_h_ && p3y > viewport_h_)) continue;

                const float dx = std::max(28.0f * density_, std::fabs(p3x - p0x) * 0.45f);
                const float p1x = p0x + dx;
                const float p1y = p0y;
                const float p2x = p3x - dx;
                const float p2y = p3y;

                float lx = p0x;
                float ly = p0y;
                for (int s = 1; s <= segs; ++s) {
                    const float t = static_cast<float>(s) / static_cast<float>(segs);
                    const float u = 1.0f - t;
                    const float bx = u * u * u * p0x + 3.0f * u * u * t * p1x + 3.0f * u * t * t * p2x + t * t * t * p3x;
                    const float by = u * u * u * p0y + 3.0f * u * u * t * p1y + 3.0f * u * t * t * p2y + t * t * t * p3y;
                    if (ly >= tracks_top && by >= tracks_top && ly <= viewport_h_ && by <= viewport_h_) {
                        emit_line(lx, ly, bx, by, color_flow, 1u, out.lines);
                    }
                    lx = bx;
                    ly = by;
                }
            }
        }
    } else {
        emit_text(
            atlas,
            view_.valid() ? "NO EVENTS IN CURRENT WINDOW" : "NO TRACE LOADED - OPEN .PERFETTO-TRACE",
            header_w_ + 16.0f * density_,
            tracks_top + 28.0f * density_,
            chart_w - 32.0f * density_,
            glyph_h * 1.05f,
            text_muted,
            out.glyphs
        );
    }

    // Pinned top ruler, FrameTimeline jank strip, and CPU sched strip drawn after scrolling lanes.
    out.rects.push_back(cull::GpuRectInstance{ 0.0f, 0.0f, viewport_w_, ruler_h_, bg_ruler, 0u, 0.0f, 0.0f });
    emit_line(0.0f, ruler_h_, viewport_w_, ruler_h_, line_border, 0u, out.lines);
    out.rects.push_back(cull::GpuRectInstance{ 0.0f, ruler_h_, viewport_w_, jank_strip_h_, bg_header, 0u, 0.0f, 0.0f });
    emit_line(0.0f, content_top, viewport_w_, content_top, line_border, 0u, out.lines);

    char tick_buf[40];
    for (int t = 0; t <= tick_count; ++t) {
        const float tx = header_w_ + (chart_w * static_cast<float>(t)) / static_cast<float>(tick_count);
        const std::int64_t ts = view_start_ns_ + (span_ns * t) / tick_count;
        emit_line(tx, ruler_h_ - 6.0f * density_, tx, ruler_h_, line_grid, 0u, out.lines);
        const auto lbl = format_time_tick(ts - trace_start_ns_, span_ns, tick_buf, sizeof(tick_buf));
        emit_text(atlas, lbl, tx + 3.0f * density_, (ruler_h_ - glyph_h) * 0.45f, 82.0f * density_, glyph_h * 0.85f, text_muted, out.glyphs);
    }

    if (has_any_timeline_data && sched_cpu_rows_ > 0u && view_.header.sched_count > 0u) {
        const float sched_row_h = kSchedRowHeightDp * density_;
        for (std::uint32_t r = 0; r < sched_cpu_rows_; ++r) {
            const float ry = content_top + static_cast<float>(r) * sched_row_h;
            const std::uint32_t row_bg = (r & 1u) ? bg_sched_odd : bg_sched_even;
            out.rects.push_back(cull::GpuRectInstance{ header_w_, ry, chart_w, sched_row_h, row_bg, 0u, 0.0f, 0.0f });
            emit_line(header_w_, ry + sched_row_h, viewport_w_, ry + sched_row_h, line_grid, 0u, out.lines);
        }
        emit_line(0.0f, tracks_top, viewport_w_, tracks_top, line_border, 0u, out.lines);

        const std::uint32_t sched_limit = std::min<std::uint32_t>(view_.header.sched_count, 20000u);
        for (std::uint32_t i = 0; i < sched_limit; ++i) {
            const auto& sh = view_.scheds[i];
            const float raw_x0 = time_to_x_locked(sh.ts_start_ns);
            const float raw_x1 = time_to_x_locked(sh.ts_start_ns + std::max<std::int64_t>(0, sh.dur_ns));
            if (raw_x1 < header_w_ || raw_x0 > viewport_w_ || (raw_x1 - raw_x0) < 0.75f) continue;
            const int row_idx = sched_row_for_cpu_locked(sh.cpu);
            if (row_idx < 0) continue;
            const float ry = content_top + static_cast<float>(row_idx) * sched_row_h + 1.0f * density_;
            const float rh = std::max(2.0f, sched_row_h - 2.0f * density_);
            const float cx0 = std::max(header_w_, raw_x0);
            const float cx1 = std::min(viewport_w_, std::max(raw_x0 + 1.5f, raw_x1));
            const bool selected = (selected_type_ == proto::kHitSched && selected_id_ == static_cast<std::int64_t>(sh.utid));
            out.rects.push_back(cull::GpuRectInstance{
                cx0, ry, std::max(1.5f, cx1 - cx0), rh,
                sched_fallback_color_abgr(sh.cpu, sh.color_rgba),
                selected ? (1u << 2) : 0u,
                1.0f * density_,
                selected ? 1.5f * density_ : 0.0f
            });
        }
    }

    const float jank_lbl_h = std::min(glyph_h * 0.78f, jank_strip_h_ - 4.0f * density_);
    const float jank_lbl_y = ruler_h_ + (jank_strip_h_ - jank_lbl_h) * 0.48f;
    if (has_any_timeline_data) {
        for (std::uint32_t i = 0; i < view_.header.jank_count; ++i) {
            const auto& j = view_.janks[i];
            const float x0 = time_to_x_locked(j.ts_start_ns);
            const float x1 = std::max(x0 + 4.0f * density_, time_to_x_locked(j.ts_start_ns + std::max<std::int64_t>(0, j.dur_ns)));
            if (x1 < header_w_ || x0 > viewport_w_) continue;
            const float cx0 = std::max(header_w_, x0);
            const float cx1 = std::min(viewport_w_, x1);
            const float cw = std::max(2.0f, cx1 - cx0);
            const bool selected = (selected_type_ == proto::kHitJank && selected_id_ == static_cast<std::int64_t>(i));
            out.rects.push_back(cull::GpuRectInstance{
                cx0, ruler_h_ + 2.0f * density_,
                cw, std::max(4.0f, jank_strip_h_ - 4.0f * density_),
                jank_color_abgr(j),
                (1u << 0) | (selected ? (1u << 2) : 0u),
                2.0f * density_,
                selected ? 2.0f * density_ : 0.0f
            });
            const auto jlbl = jank_short_label(j.jank_mask);
            if (cw >= 24.0f * density_) {
                emit_text(atlas, jlbl, cx0 + 3.0f * density_, jank_lbl_y, cw - 6.0f * density_, jank_lbl_h, text_dark, out.glyphs);
            }
            emit_line(cx0, content_top, cx0, viewport_h_, (color_jank & 0x00FFFFFFu) | 0x26000000u, 0u, out.lines);
        }
    }

    // Pinned left header column drawn last so horizontal slices never bleed under labels.
    out.rects.push_back(cull::GpuRectInstance{ 0.0f, ruler_h_, header_w_, viewport_h_ - ruler_h_, bg_header, 0u, 0.0f, 0.0f });
    emit_line(header_w_, 0.0f, header_w_, viewport_h_, line_border, 0u, out.lines);
    emit_line(0.0f, content_top, header_w_, content_top, line_border, 0u, out.lines);

    char jank_hdr[32];
    if (view_.valid() && view_.header.jank_count > 0u) {
        std::snprintf(jank_hdr, sizeof(jank_hdr), "JANKS (%u)", view_.header.jank_count);
    } else {
        std::snprintf(jank_hdr, sizeof(jank_hdr), "JANKS");
    }
    emit_text(
        atlas,
        jank_hdr,
        6.0f * density_,
        jank_lbl_y,
        header_w_ - 10.0f * density_,
        jank_lbl_h,
        (view_.valid() && view_.header.jank_count > 0u) ? color_jank_text : text_muted,
        out.glyphs
    );

    if (sched_cpu_rows_ > 0u) {
        const float sched_row_h = kSchedRowHeightDp * density_;
        const float cpu_glyph_h = std::min(glyph_h * 0.72f, sched_row_h - 2.0f * density_);
        char cpu_lbl[16];
        for (std::uint32_t r = 0; r < sched_cpu_rows_; ++r) {
            const float ry = content_top + static_cast<float>(r) * sched_row_h;
            const int cn = std::snprintf(cpu_lbl, sizeof(cpu_lbl), "CPU %d", sched_cpu_ids_[r]);
            if (cn > 0) {
                emit_text(
                    atlas,
                    std::string_view(cpu_lbl, static_cast<std::size_t>(std::min(cn, static_cast<int>(sizeof(cpu_lbl) - 1)))),
                    6.0f * density_,
                    ry + (sched_row_h - cpu_glyph_h) * 0.45f,
                    header_w_ - 12.0f * density_,
                    cpu_glyph_h,
                    text_muted,
                    out.glyphs
                );
            }
            emit_line(0.0f, ry + sched_row_h, header_w_, ry + sched_row_h, line_grid, 0u, out.lines);
        }
        emit_line(0.0f, tracks_top, header_w_, tracks_top, line_border, 0u, out.lines);
    }

    // Track header labels scrolled cleanly in world space.
    for (const auto& lay : track_layouts_) {
        const float sy = tracks_top + lay.y_top - scroll_y_;
        if (sy + lay.height < tracks_top || sy > viewport_h_) continue;
        const float label_y = sy + 6.0f * density_;
        if (label_y + glyph_h < tracks_top || label_y > viewport_h_) continue;
        const auto& tr = view_.tracks[lay.track_index];
        const auto name = view_.lookup_string(tr.name_offset, tr.name_len);
        emit_text(atlas, name, 6.0f * density_, label_y, header_w_ - 12.0f * density_, glyph_h * 0.9f, text_primary, out.glyphs);
    }

    // Area selection overlay box.
    if (area_active_) {
        const float ax0 = std::min(area_x0_, area_x1_);
        const float ax1 = std::max(area_x0_, area_x1_);
        const float ay0 = std::max(content_top, std::min(area_y0_, area_y1_));
        const float ay1 = std::min(viewport_h_, std::max(area_y0_, area_y1_));
        out.rects.push_back(cull::GpuRectInstance{ ax0, ay0, std::max(1.0f, ax1 - ax0), std::max(1.0f, ay1 - ay0), color_select, (1u << 2), 0.0f, 1.5f * density_ });
        emit_line(ax0, content_top, ax0, viewport_h_, color_select_edge, 0u, out.lines);
        emit_line(ax1, content_top, ax1, viewport_h_, color_select_edge, 0u, out.lines);
    }
}

bool TimelineController::has_active_animation() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (input_locked_.load(std::memory_order_acquire)) {
        return focusing_;
    }
    return flinging_ || focusing_ || area_dragging_;
}

bool TimelineController::needs_viewport_refresh_locked() const noexcept {
    if (view_mode_ != proto::kViewModeTimeline || buffer_is_flamegraph_only_) {
        return false;
    }
    if (!has_cached_window_ || !view_.valid()) {
        return true;
    }

    // 1. Horizontal overscan edge check (within 15% of uploaded window edge).
    const std::int64_t uploaded_span = std::max<std::int64_t>(kMinZoomSpanNs, uploaded_end_ns_ - uploaded_start_ns_);
    const std::int64_t edge_margin = static_cast<std::int64_t>(static_cast<double>(uploaded_span) * 0.15);
    const bool near_left_edge = (view_start_ns_ < uploaded_start_ns_ + edge_margin) && (uploaded_start_ns_ > trace_start_ns_);
    const bool near_right_edge = (view_end_ns_ > uploaded_end_ns_ - edge_margin) && (uploaded_end_ns_ < trace_end_ns_);
    if (near_left_edge || near_right_edge) {
        return true;
    }

    // 2. Zoom scale change check (> 1.30x or < 0.77x vs uploaded span).
    const std::int64_t cur_span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
    const std::int64_t ref_span = std::max<std::int64_t>(kMinZoomSpanNs, uploaded_ref_span_ns_);
    const double ratio = static_cast<double>(cur_span) / static_cast<double>(ref_span);
    const bool covers_full_trace = (uploaded_start_ns_ <= trace_start_ns_) && (uploaded_end_ns_ >= trace_end_ns_);
    if (ratio < 0.77 || (ratio > 1.30 && !covers_full_trace)) {
        return true;
    }

    // 3. Vertical scroll overscan check (> 35% of viewport height).
    const float content_h = std::max(1.0f, viewport_h_ - ruler_h_ - jank_strip_h_ - sched_strip_h_);
    if (total_content_h_ > content_h && std::fabs(scroll_y_ - uploaded_scroll_y_) > 0.35f * viewport_h_) {
        return true;
    }

    return false;
}

bool TimelineController::needs_viewport_refresh() const noexcept {
    if (input_locked_.load(std::memory_order_acquire)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    return needs_viewport_refresh_locked();
}

ViewportWindow TimelineController::get_viewport_window() const noexcept {
    ViewportWindow w{};
    std::lock_guard<std::mutex> lock(mutex_);
    w.view_start_ns = view_start_ns_;
    w.view_end_ns = view_end_ns_;
    w.scroll_y_px = scroll_y_;
    if (area_active_) {
        const float ax0 = std::min(area_x0_, area_x1_);
        const float ax1 = std::max(area_x0_, area_x1_);
        w.area_start_ns = x_to_time_locked(ax0);
        w.area_end_ns = x_to_time_locked(ax1);
    }
    w.needs_refresh = !input_locked_.load(std::memory_order_acquire) && needs_viewport_refresh_locked();
    return w;
}

std::int64_t TimelineController::view_start_ns() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return view_start_ns_;
}

std::int64_t TimelineController::view_end_ns() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return view_end_ns_;
}

float TimelineController::scroll_y_px() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return scroll_y_;
}

std::int32_t TimelineController::view_mode() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return view_mode_;
}

std::uint32_t TimelineController::track_count() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return view_.valid() ? view_.header.track_count : 0u;
}

std::uint32_t TimelineController::slice_count() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return view_.valid() ? view_.header.slice_count : 0u;
}

std::uint32_t TimelineController::flame_count() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return view_.valid() ? view_.header.flame_count : 0u;
}

bool TimelineController::consume_dirty() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    const bool d = dirty_;
    dirty_ = false;
    return d;
}

void TimelineController::mark_dirty() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    dirty_ = true;
}

} // namespace ptbf::timeline
