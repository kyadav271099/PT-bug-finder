#include "timeline_controller.hpp"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>

namespace ptbf::timeline {

namespace {
constexpr std::int64_t kMinZoomSpanNs = 100'000LL;
constexpr std::int64_t kMinFocusBugSpanNs = 25'000'000LL;
constexpr float kMinTrackHeightDp = 40.0f;
constexpr float kSliceRowHeightDp = 22.0f;
constexpr float kCounterTrackHeightDp = 56.0f;
constexpr float kRulerHeightDp = 34.0f;
constexpr float kJankStripHeightDp = 18.0f;
constexpr float kSchedRowHeightDp = 11.0f;
constexpr float kSchedStripBottomGapDp = 4.0f;

constexpr float kGutterMinPx = 150.0f;
constexpr float kGutterMaxPx = 260.0f;
constexpr float kGutterFraction = 0.24f;
constexpr std::uint32_t kHeaderFlagFlamegraphOnly = 1u;

constexpr double kPxFixedScale = 1024.0;
constexpr double kLogZoomFixedScale = 1'048'576.0;
constexpr float kFlingStopSpeedPxS = 55.0f;
constexpr float kPanMicroJitterDeadbandPx = 0.5f;
constexpr double kCameraChangeThresholdPx = 0.5;

inline std::uint64_t fnv1a_hash64(const void* data, std::size_t len) noexcept {
    const auto* bytes = static_cast<const std::uint8_t*>(data);
    std::uint64_t h = 14695981039346656037ULL;
    for (std::size_t i = 0; i < len; ++i) {
        h ^= static_cast<std::uint64_t>(bytes[i]);
        h *= 1099511628211ULL;
    }
    return h;
}

inline std::int64_t to_fixed_i64(double value, double scale) noexcept {
    const double clamped = std::clamp(value * scale, -1.0e15, 1.0e15);
    return static_cast<std::int64_t>(std::llround(clamped));
}

inline std::uint32_t accent_color_abgr(std::uint8_t accent_code) noexcept {
    switch (accent_code) {
        case 1: return proto::argb_to_abgr(0xFF3B82F6u); // Blue: CPU Sched
        case 2: return proto::argb_to_abgr(0xFFF59E0Bu); // Amber: FrameTimeline Jank
        case 3: return proto::argb_to_abgr(0xFF10B981u); // Emerald: Counter
        case 4: return proto::argb_to_abgr(0xFFA855F7u); // Purple: Thread State
        default: return proto::argb_to_abgr(0xFF06B6D4u); // Cyan: Slice
    }
}

inline std::uint32_t thread_state_color_abgr(std::uint8_t code) noexcept {
    switch (code) {
        case proto::kThreadStateRunning: return proto::argb_to_abgr(0xFF10B981u);
        case proto::kThreadStateRunnable: return proto::argb_to_abgr(0xFF84CC16u);
        case proto::kThreadStateSleeping: return proto::argb_to_abgr(0xFF334155u);
        case proto::kThreadStateUninterruptible: return proto::argb_to_abgr(0xFFF97316u);
        case proto::kThreadStateStopped: return proto::argb_to_abgr(0xFFEF4444u);
        default: return proto::argb_to_abgr(0xFF475569u);
    }
}

inline std::uint32_t jank_color_abgr(const proto::BinaryJankMarker& j) noexcept {
    const bool app_jank = (j.jank_mask & 8u) != 0u;
    const bool sf_jank = (j.jank_mask & (2u | 4u | 32u | 256u)) != 0u;
    if (app_jank) return proto::argb_to_abgr(0xFFEF4444u);
    if (sf_jank) return proto::argb_to_abgr(0xFFF97316u);
    if (j.color_rgba != 0u) return proto::argb_to_abgr(j.color_rgba);
    return proto::argb_to_abgr(0xFFF59E0Bu);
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

inline std::string_view format_time_tick(
    std::int64_t rel_ns, std::int64_t span_ns, char* buf, std::size_t buf_sz
) noexcept {
    const char* sign = (rel_ns < 0) ? "-" : "+";
    const double abs_ns = std::fabs(static_cast<double>(rel_ns));
    int n = 0;
    if (span_ns < 100'000LL) {
        n = std::snprintf(buf, buf_sz, "%s%.1fus", sign, abs_ns * 1e-3);
    } else if (span_ns < 100'000'000LL) {
        n = std::snprintf(buf, buf_sz, "%s%.2fms", sign, abs_ns * 1e-6);
    } else if (span_ns < 2'000'000'000LL) {
        n = std::snprintf(buf, buf_sz, "%s%.3fs", sign, abs_ns * 1e-9);
    } else if (span_ns < 60'000'000'000LL) {
        n = std::snprintf(buf, buf_sz, "%s%.2fs", sign, abs_ns * 1e-9);
    } else {
        n = std::snprintf(buf, buf_sz, "%s%.1fs", sign, abs_ns * 1e-9);
    }
    return (n > 0)
        ? std::string_view(buf, static_cast<std::size_t>(std::min(n, static_cast<int>(buf_sz - 1))))
        : std::string_view{};
}

inline std::string_view format_span_compact(
    std::int64_t span_ns, char* buf, std::size_t buf_sz
) noexcept {
    const double abs_ns = std::fabs(static_cast<double>(std::max<std::int64_t>(0, span_ns)));
    int n = 0;
    if (abs_ns < 1'000'000.0) {
        n = std::snprintf(buf, buf_sz, "%.1fus", abs_ns * 1e-3);
    } else if (abs_ns < 1'000'000'000.0) {
        n = std::snprintf(buf, buf_sz, "%.2fms", abs_ns * 1e-6);
    } else if (abs_ns < 60'000'000'000.0) {
        n = std::snprintf(buf, buf_sz, "%.2fs", abs_ns * 1e-9);
    } else {
        n = std::snprintf(buf, buf_sz, "%.1fs", abs_ns * 1e-9);
    }
    return (n > 0)
        ? std::string_view(buf, static_cast<std::size_t>(std::min(n, static_cast<int>(buf_sz - 1))))
        : std::string_view{};
}

inline float measure_ascii_text(
    const font::AtlasData& atlas, std::string_view text, float glyph_h
) noexcept {
    float w = 0.0f;
    for (char ch : text) {
        w += font::glyph_for_char(atlas, ch).advance * glyph_h;
    }
    return w;
}

inline bool detect_flamegraph_only_packet(const proto::ViewportHeader& hdr) noexcept {
    return ((hdr.flags & kHeaderFlagFlamegraphOnly) != 0u) ||
           (hdr.track_count == 0u && hdr.slice_count == 0u && hdr.sched_count == 0u &&
            hdr.jank_count == 0u && hdr.flame_count > 0u);
}

inline std::uint32_t sched_fallback_color_abgr(std::int32_t cpu, std::uint32_t raw_argb) noexcept {
    if ((raw_argb & 0x00FFFFFFu) != 0u) {
        return (proto::argb_to_abgr(raw_argb) & 0x00FFFFFFu) | 0xE6000000u;
    }
    static constexpr std::uint32_t kCpuPalette[8] = {
        0xE638BDF8u, 0xE610B981u, 0xE6A78BFAu, 0xE6F59E0Bu,
        0xE622D3EEu, 0xE6FB7185u, 0xE684CC16u, 0xE6F97316u,
    };
    return proto::argb_to_abgr(kCpuPalette[static_cast<std::uint32_t>(std::max(0, cpu)) & 7u]);
}

inline bool clip_vertical_rect(float& y, float& h, float clip_top, float clip_bottom) noexcept {
    const float y0 = std::max(y, clip_top);
    const float y1 = std::min(y + h, clip_bottom);
    if (y1 <= y0) return false;
    y = y0;
    h = y1 - y0;
    return true;
}

inline bool clip_segment_2d(
    float& x0, float& y0, float& x1, float& y1,
    float left, float top, float right, float bottom
) noexcept {
    const float dx = x1 - x0;
    const float dy = y1 - y0;
    float t0 = 0.0f, t1 = 1.0f;
    auto clip = [&t0, &t1](float p, float q) noexcept -> bool {
        if (p == 0.0f) return q >= 0.0f;
        const float r = q / p;
        if (p < 0.0f) {
            if (r > t1) return false;
            if (r > t0) t0 = r;
        } else {
            if (r < t0) return false;
            if (r < t1) t1 = r;
        }
        return true;
    };
    if (!clip(-dx, x0 - left) || !clip(dx, right - x0) || !clip(-dy, y0 - top) || !clip(dy, bottom - y0)) {
        return false;
    }
    const float nx0 = x0 + t0 * dx, ny0 = y0 + t0 * dy;
    const float nx1 = x0 + t1 * dx, ny1 = y0 + t1 * dy;
    x0 = nx0; y0 = ny0; x1 = nx1; y1 = ny1;
    return true;
}

inline char decode_utf8_to_ascii(std::string_view s, std::size_t& idx) noexcept {
    const auto b0 = static_cast<unsigned char>(s[idx]);
    if (b0 < 0x80u) {
        ++idx;
        return static_cast<char>(b0);
    }
    std::uint32_t cp = '?';
    if ((b0 & 0xE0u) == 0xC0u && idx + 1u < s.size()) {
        cp = ((b0 & 0x1Fu) << 6) | (static_cast<unsigned char>(s[idx + 1u]) & 0x3Fu);
        idx += 2u;
    } else if ((b0 & 0xF0u) == 0xE0u && idx + 2u < s.size()) {
        cp = ((b0 & 0x0Fu) << 12) | ((static_cast<unsigned char>(s[idx + 1u]) & 0x3Fu) << 6) |
             (static_cast<unsigned char>(s[idx + 2u]) & 0x3Fu);
        idx += 3u;
    } else if ((b0 & 0xF8u) == 0xF0u && idx + 3u < s.size()) {
        cp = ((b0 & 0x07u) << 18) | ((static_cast<unsigned char>(s[idx + 1u]) & 0x3Fu) << 12) |
             ((static_cast<unsigned char>(s[idx + 2u]) & 0x3Fu) << 6) |
             (static_cast<unsigned char>(s[idx + 3u]) & 0x3Fu);
        idx += 4u;
    } else {
        ++idx;
        return '?';
    }
    switch (cp) {
        case 0x00B7u: case 0x2022u: case 0x2026u: return '.';
        case 0x2013u: case 0x2014u: case 0x2212u: return '-';
        case 0x00D7u: return 'x';
        case 0x2192u: return '>';
        case 0x2190u: return '<';
        case 0x00A0u: return ' ';
        default: return (cp >= 32u && cp <= 126u) ? static_cast<char>(cp) : '?';
    }
}

inline bool starts_with_sv(std::string_view s, std::string_view prefix) noexcept {
    return s.size() >= prefix.size() && s.substr(0, prefix.size()) == prefix;
}
} // namespace

TimelineController::TimelineController()
    : track_layouts_ref_(std::make_shared<const std::vector<TrackLayout>>()) {
    hit_snapshot_.track_layouts = track_layouts_ref_;
}

void TimelineController::update_gutter_width_locked() noexcept {
    if (!track_gutter_visible_) {
        header_w_ = 0.0f;
        return;
    }
    const float desired = std::clamp(viewport_w_ * kGutterFraction, kGutterMinPx, kGutterMaxPx);
    header_w_ = std::min(desired, std::max(1.0f, viewport_w_ * 0.55f));
}

void TimelineController::set_viewport_size(float width_px, float height_px, float density) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if ((width_px <= 1.0f || height_px <= 1.0f) && viewport_w_ > 1.0f && viewport_h_ > 1.0f) {
        return;
    }
    const float next_w = std::max(1.0f, width_px);
    const float next_h = std::max(1.0f, height_px);
    const float next_d = std::clamp(density, 1.0f, 6.0f);
    if (std::fabs(next_w - viewport_w_) < 0.5f &&
        std::fabs(next_h - viewport_h_) < 0.5f &&
        std::fabs(next_d - density_) < 0.001f) {
        return;
    }
    viewport_w_ = next_w;
    viewport_h_ = next_h;
    density_ = next_d;
    update_gutter_width_locked();
    ruler_h_ = kRulerHeightDp * density_;
    jank_strip_h_ = kJankStripHeightDp * density_;
    sched_strip_h_ = compute_sched_strip_height_locked();
    clamp_vertical_scroll_locked();
    publish_window_snapshot_locked();
    mark_scene_changed_locked();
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
        publish_window_snapshot_locked();
        mark_scene_changed_locked();
    }
}

void TimelineController::set_selected_item(std::int32_t item_type, std::int64_t item_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    const std::int64_t next_ts = (item_type == proto::kHitNone) ? -1 : selected_ts_ns_;
    if (selected_type_ != item_type || selected_id_ != item_id || selected_ts_ns_ != next_ts) {
        selected_type_ = item_type;
        selected_id_ = item_id;
        selected_ts_ns_ = next_ts;
        mark_scene_changed_locked();
    }
}

void TimelineController::set_selected_item_at(
    std::int32_t item_type, std::int64_t item_id, std::int64_t ts_ns
) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    const std::int64_t next_ts = (item_type == proto::kHitNone) ? -1 : ts_ns;
    if (selected_type_ != item_type || selected_id_ != item_id || selected_ts_ns_ != next_ts) {
        selected_type_ = item_type;
        selected_id_ = item_id;
        selected_ts_ns_ = next_ts;
        mark_scene_changed_locked();
    }
}

void TimelineController::set_search_highlight_slice_id(std::int64_t slice_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (search_slice_id_ != slice_id) {
        search_slice_id_ = slice_id;
        mark_scene_changed_locked();
    }
}

void TimelineController::set_track_gutter_visible(bool visible) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (track_gutter_visible_ == visible) return;
    track_gutter_visible_ = visible;
    update_gutter_width_locked();
    publish_window_snapshot_locked();
    mark_scene_changed_locked();
}

bool TimelineController::is_track_gutter_visible() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return track_gutter_visible_;
}

void TimelineController::set_input_locked(bool locked) noexcept {
    input_locked_.store(locked, std::memory_order_release);
    if (locked) {
        // Strictly lock-free: cancel active fling/drag on the next render tick without blocking main.
        pending_scroll_dx_fp_.store(0, std::memory_order_relaxed);
        pending_scroll_dy_fp_.store(0, std::memory_order_relaxed);
        pending_zoom_log_fp_.store(0, std::memory_order_relaxed);
        pending_has_zoom_.store(false, std::memory_order_release);
        pending_has_fling_.store(false, std::memory_order_release);
        pending_area_has_start_.store(false, std::memory_order_release);
        pending_area_has_move_.store(false, std::memory_order_release);
        pending_area_finish_.store(false, std::memory_order_release);
        pending_cancel_input_.store(true, std::memory_order_release);
        needs_refresh_cached_.store(false, std::memory_order_release);
        input_dirty_.store(true, std::memory_order_release);
    }
}

bool TimelineController::is_input_locked() const noexcept {
    return input_locked_.load(std::memory_order_acquire);
}

bool TimelineController::upload_viewport_buffer(const void* data, std::size_t byte_len) {
    return upload_viewport_buffer_checked(data, byte_len, nullptr, nullptr);
}

bool TimelineController::upload_viewport_buffer_checked(
    const void* data, std::size_t byte_len, proto::ParseStatus* out_status, const char** out_detail
) {
    proto::ViewportView parsed{};
    if (!proto::parse_viewport_buffer_ex(data, byte_len, parsed, out_status, out_detail)) {
        return false;
    }
    const std::uint64_t packet_hash = fnv1a_hash64(data, parsed.size);
    std::lock_guard<std::mutex> lock(mutex_);
    const bool flame_only = detect_flamegraph_only_packet(parsed.header);
    const bool prev_flame_only = buffer_is_flamegraph_only_;
    const bool hash_changed = !has_last_buffer_hash_ || packet_hash != last_buffer_hash_ || (flame_only != prev_flame_only);
    if (flame_only && !hash_changed && view_.valid()) {
        return true;
    }

    const std::int64_t pkt_start = parsed.header.ts_start_ns;
    const std::int64_t pkt_end = std::max(pkt_start + kMinZoomSpanNs, parsed.header.ts_end_ns);
    const bool uninitialized_view = !has_timeline_bounds_ || view_end_ns_ <= view_start_ns_ ||
                                    (view_start_ns_ == 0 && view_end_ns_ == 1'000'000'000LL);
    const bool disjoint_from_trace = has_timeline_bounds_ && (pkt_end < trace_start_ns_ || pkt_start > trace_end_ns_);
    const bool bounds_reset = uninitialized_view || disjoint_from_trace;
    if (!flame_only && !hash_changed && !bounds_reset && has_cached_window_ && view_.valid()) {
        return true;
    }

    auto next_raw = std::make_shared<std::vector<std::uint8_t>>(parsed.size);
    std::memcpy(next_raw->data(), data, parsed.size);
    if (!proto::parse_viewport_buffer_ex(next_raw->data(), next_raw->size(), view_, out_status, out_detail)) {
        raw_buffer_ref_.reset();
        view_ = proto::ViewportView{};
        track_layouts_ref_ = std::make_shared<const std::vector<TrackLayout>>();
        buffer_is_flamegraph_only_ = false;
        has_cached_window_ = false;
        has_timeline_bounds_ = false;
        has_last_buffer_hash_ = false;
        last_buffer_hash_ = 0u;
        sched_cpu_rows_ = 0u;
        sched_strip_h_ = 0.0f;
        total_content_h_ = 0.0f;
        total_track_count_ = 0u;
        flame_content_h_ = 0.0f;
        publish_window_snapshot_locked();
        mark_scene_changed_locked();
        return false;
    }
    raw_buffer_ref_ = std::move(next_raw);
    buffer_is_flamegraph_only_ = flame_only;
    if (flame_only) {
        rebuild_layout_locked();
        clamp_vertical_scroll_locked();
        last_buffer_hash_ = packet_hash;
        has_last_buffer_hash_ = true;
        publish_window_snapshot_locked();
        mark_scene_changed_locked();
        return true;
    }

    if (bounds_reset) {
        trace_start_ns_ = pkt_start;
        trace_end_ns_ = pkt_end;
        view_start_ns_ = pkt_start;
        view_end_ns_ = pkt_end;
        scroll_y_ = 0.0f;
        has_timeline_bounds_ = true;
    } else {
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
    last_buffer_hash_ = packet_hash;
    has_last_buffer_hash_ = true;
    publish_window_snapshot_locked();
    mark_scene_changed_locked();
    return true;
}

bool TimelineController::is_flamegraph_buffer_locked() const noexcept {
    return view_.valid() && (buffer_is_flamegraph_only_ || detect_flamegraph_only_packet(view_.header));
}

bool TimelineController::is_flamegraph_active_locked() const noexcept {
    return view_mode_ == proto::kViewModeFlamegraph || is_flamegraph_buffer_locked();
}

float TimelineController::compute_sched_strip_height_locked() const noexcept {
    if (sched_cpu_rows_ == 0u) return 0.0f;
    return static_cast<float>(sched_cpu_rows_) * (kSchedRowHeightDp * density_) + kSchedStripBottomGapDp * density_;
}

int TimelineController::sched_row_for_cpu_locked(std::int32_t cpu) const noexcept {
    if (sched_cpu_rows_ == 0u) return -1;
    for (std::uint32_t i = 0; i < sched_cpu_rows_; ++i) {
        if (sched_cpu_ids_[i] == cpu) return static_cast<int>(i);
    }
    return static_cast<int>(static_cast<std::uint32_t>(std::max(0, cpu)) % sched_cpu_rows_);
}

void TimelineController::rebuild_layout_locked() {
    auto next_layouts = std::make_shared<std::vector<TrackLayout>>();
    slice_id_to_index_.clear();
    utid_to_track_index_.clear();
    sched_cpu_rows_ = 0u;
    sched_strip_h_ = 0.0f;
    total_content_h_ = 0.0f;
    total_track_count_ = 0u;
    flame_content_h_ = 0.0f;
    if (!view_.valid()) {
        track_layouts_ref_ = std::move(next_layouts);
        return;
    }

    if (view_.header.flame_count > 0u) {
        std::uint16_t max_depth = 0u;
        for (std::uint32_t i = 0; i < view_.header.flame_count; ++i) {
            max_depth = std::max(max_depth, view_.flames[i].depth);
        }
        flame_content_h_ = static_cast<float>(static_cast<std::uint32_t>(max_depth) + 1u) * (kSliceRowHeightDp * density_);
    }
    if (buffer_is_flamegraph_only_) {
        track_layouts_ref_ = std::move(next_layouts);
        return;
    }

    if (view_.header.sched_count > 0u) {
        std::array<std::int32_t, kMaxSchedCpuRows> cpus{};
        std::uint32_t cpu_cnt = 0u;
        const std::uint32_t scan_limit = std::min<std::uint32_t>(view_.header.sched_count, 20000u);
        for (std::uint32_t i = 0; i < scan_limit; ++i) {
            const std::int32_t cpu = view_.scheds[i].cpu;
            if (cpu < 0) continue;
            bool exists = false;
            for (std::uint32_t j = 0; j < cpu_cnt; ++j) {
                if (cpus[j] == cpu) { exists = true; break; }
            }
            if (!exists) {
                if (cpu_cnt < kMaxSchedCpuRows) {
                    cpus[cpu_cnt++] = cpu;
                } else {
                    std::uint32_t max_idx = 0u;
                    for (std::uint32_t j = 1; j < kMaxSchedCpuRows; ++j) {
                        if (cpus[j] > cpus[max_idx]) max_idx = j;
                    }
                    if (cpu < cpus[max_idx]) cpus[max_idx] = cpu;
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
    next_layouts->reserve(tc);
    utid_to_track_index_.reserve(tc);
    std::vector<std::uint16_t> max_depths(tc, 1u);

    const std::uint32_t sc = view_.header.slice_count;
    slice_id_to_index_.reserve(sc);
    for (std::uint32_t i = 0; i < sc; ++i) {
        const auto& sl = view_.slices[i];
        slice_id_to_index_.emplace(sl.slice_id, i);
        if (sl.track_index < tc) {
            const auto d = static_cast<std::uint16_t>(std::min<std::uint32_t>(16u, static_cast<std::uint32_t>(sl.depth) + 1u));
            if (d > max_depths[sl.track_index]) max_depths[sl.track_index] = d;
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
        lay.flags = tr.flags;
        lay.utid = tr.utid;
        const float world_y = (std::isfinite(tr.y_offset) && tr.y_offset >= 0.0f) ? tr.y_offset : 0.0f;
        lay.y_top = (world_y > y) ? world_y : y;
        lay.max_depth = max_depths[t];

        const auto tr_name = view_.lookup_string(tr.name_offset, tr.name_len);
        if (tr.kind == proto::kTrackKindCounter) {
            lay.height = counter_h;
            lay.accent = TrackAccent::CounterEmerald;
        } else if (tr.track_id == -2000 || starts_with_sv(tr_name, "FrameTimeline")) {
            lay.height = min_h;
            lay.accent = TrackAccent::JankAmber;
        } else if ((tr.track_id <= -1000 && tr.track_id > -2000) || starts_with_sv(tr_name, "CPU ")) {
            lay.height = min_h * 0.78f;
            lay.accent = TrackAccent::SchedBlue;
        } else {
            lay.height = std::max(min_h, static_cast<float>(lay.max_depth) * row_h + 6.0f * density_);
            lay.accent = TrackAccent::SliceCyan;
        }
        if (tr.kind != proto::kTrackKindCounter && tr.utid > 0) {
            utid_to_track_index_.emplace(tr.utid, t);
        }
        next_layouts->push_back(lay);
        y = lay.y_top + lay.height + gap;
    }

    const std::uint32_t state_scan = std::min<std::uint32_t>(view_.header.state_count, 20000u);
    for (std::uint32_t i = 0; i < state_scan; ++i) {
        const auto it = utid_to_track_index_.find(view_.states[i].utid);
        if (it != utid_to_track_index_.end() && it->second < next_layouts->size()) {
            (*next_layouts)[it->second].has_thread_states = true;
        }
    }

    const float header_total_h =
        (std::isfinite(view_.header.total_content_height_px) && view_.header.total_content_height_px > 0.0f)
            ? view_.header.total_content_height_px : 0.0f;
    // Match Rust viewport_bridge.rs content height 1:1 when provided so scrollY can never
    // overshoot past totalTracks into an empty page (tracks=0).
    total_content_h_ = (header_total_h > 0.0f) ? header_total_h : std::max(0.0f, y);
    track_layouts_ref_ = std::move(next_layouts);
}

void TimelineController::clamp_horizontal_view_locked() noexcept {
    if (!has_timeline_bounds_) return;
    const std::int64_t trace_span = std::max(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const std::int64_t span = std::clamp(view_end_ns_ - view_start_ns_, kMinZoomSpanNs, trace_span);
    if (view_start_ns_ < trace_start_ns_) view_start_ns_ = trace_start_ns_;
    view_end_ns_ = view_start_ns_ + span;
    if (view_end_ns_ > trace_end_ns_) {
        view_end_ns_ = trace_end_ns_;
        view_start_ns_ = std::max(trace_start_ns_, view_end_ns_ - span);
    }
}

float TimelineController::max_vertical_scroll_locked() const noexcept {
    const bool flame_mode = is_flamegraph_active_locked();
    if (!flame_mode && total_track_count_ == 0u) {
        return 0.0f;
    }
    const float canvas_height_px = std::max(1.0f, viewport_h_ - ruler_h_);
    const float content_h = flame_mode ? flame_content_h_ : total_content_h_;
    return std::max(0.0f, content_h - canvas_height_px);
}

void TimelineController::clamp_vertical_scroll_locked() noexcept {
    if (!std::isfinite(scroll_y_)) scroll_y_ = 0.0f;
    scroll_y_ = std::clamp(scroll_y_, 0.0f, max_vertical_scroll_locked());
}

void TimelineController::clamp_view_locked() noexcept {
    clamp_horizontal_view_locked();
    clamp_vertical_scroll_locked();
}

void TimelineController::mark_scene_changed_locked() noexcept {
    last_gen_view_start_ns_ = view_start_ns_;
    last_gen_view_end_ns_ = view_end_ns_;
    last_gen_scroll_y_ = scroll_y_;
    scene_generation_.fetch_add(1u, std::memory_order_release);
    dirty_.store(true, std::memory_order_release);
}

bool TimelineController::camera_moved_significant_locked() const noexcept {
    const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
    const double span = static_cast<double>(std::max<std::int64_t>(1, last_gen_view_end_ns_ - last_gen_view_start_ns_));
    const double dx_start_px = std::fabs(static_cast<double>(view_start_ns_ - last_gen_view_start_ns_)) * static_cast<double>(chart_w) / span;
    const double dx_end_px = std::fabs(static_cast<double>(view_end_ns_ - last_gen_view_end_ns_)) * static_cast<double>(chart_w) / span;
    const float dy_px = std::fabs(scroll_y_ - last_gen_scroll_y_);
    return std::max(dx_start_px, dx_end_px) >= kCameraChangeThresholdPx || dy_px >= static_cast<float>(kCameraChangeThresholdPx);
}

void TimelineController::publish_window_snapshot_locked() noexcept {
    const std::uint64_t seq = window_seq_.load(std::memory_order_relaxed);
    window_seq_.store(seq + 1u, std::memory_order_release);
    // Guarantee ARM64 readers observe the odd seqlock sequence before any payload write.
    std::atomic_thread_fence(std::memory_order_release);
    std::uint32_t scroll_bits = 0u;
    std::memcpy(&scroll_bits, &scroll_y_, sizeof(scroll_bits));
    const bool need_ref = !input_locked_.load(std::memory_order_acquire) && needs_viewport_refresh_locked();
    snap_view_start_ns_.store(view_start_ns_, std::memory_order_relaxed);
    snap_view_end_ns_.store(view_end_ns_, std::memory_order_relaxed);
    snap_scroll_y_bits_.store(scroll_bits, std::memory_order_relaxed);
    if (area_active_) {
        snap_area_start_ns_.store(x_to_time_locked(std::min(area_x0_, area_x1_)), std::memory_order_relaxed);
        snap_area_end_ns_.store(x_to_time_locked(std::max(area_x0_, area_x1_)), std::memory_order_relaxed);
    } else {
        snap_area_start_ns_.store(0, std::memory_order_relaxed);
        snap_area_end_ns_.store(0, std::memory_order_relaxed);
    }
    snap_needs_refresh_.store(need_ref, std::memory_order_relaxed);
    needs_refresh_cached_.store(need_ref, std::memory_order_release);
    window_seq_.store(seq + 2u, std::memory_order_release);
    publish_hit_snapshot_locked();
}

void TimelineController::publish_hit_snapshot_locked() noexcept {
    std::lock_guard<std::mutex> hlock(hit_snapshot_mutex_);
    hit_snapshot_.raw_buffer = raw_buffer_ref_;
    hit_snapshot_.track_layouts = track_layouts_ref_;
    hit_snapshot_.view = view_;
    hit_snapshot_.viewport_w = viewport_w_;
    hit_snapshot_.viewport_h = viewport_h_;
    hit_snapshot_.density = density_;
    hit_snapshot_.header_w = header_w_;
    hit_snapshot_.ruler_h = ruler_h_;
    hit_snapshot_.jank_strip_h = jank_strip_h_;
    hit_snapshot_.sched_strip_h = sched_strip_h_;
    hit_snapshot_.scroll_y = scroll_y_;
    hit_snapshot_.view_start_ns = view_start_ns_;
    hit_snapshot_.view_end_ns = view_end_ns_;
    hit_snapshot_.flame_mode = is_flamegraph_active_locked();
    hit_snapshot_.sched_cpu_rows = sched_cpu_rows_;
    hit_snapshot_.sched_cpu_ids = sched_cpu_ids_;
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
    if (input_locked_.load(std::memory_order_acquire) || !std::isfinite(dx_px) || !std::isfinite(dy_px)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    flinging_ = false;
    focusing_ = false;
    if (!is_flamegraph_active_locked()) {
        const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
        const std::int64_t trace_span = has_timeline_bounds_
            ? std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_)
            : std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
        const std::int64_t span = std::clamp(view_end_ns_ - view_start_ns_, kMinZoomSpanNs, trace_span);
        const auto dt_ns = static_cast<std::int64_t>((static_cast<double>(dx_px) / static_cast<double>(chart_w)) * static_cast<double>(span));
        const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
        view_start_ns_ = std::clamp(view_start_ns_ + dt_ns, trace_start_ns_, max_start);
        view_end_ns_ = view_start_ns_ + span;
    }
    scroll_y_ += dy_px;
    clamp_vertical_scroll_locked();
    publish_window_snapshot_locked();
    if (camera_moved_significant_locked()) {
        mark_scene_changed_locked();
        return true;
    }
    return false;
}

bool TimelineController::on_pan(float dx_px, float dy_px) noexcept {
    return on_scroll(-dx_px, -dy_px);
}

bool TimelineController::on_pinch_zoom(float focal_x_px, float scale_factor) noexcept {
    if (input_locked_.load(std::memory_order_acquire) || scale_factor <= 0.01f || !std::isfinite(scale_factor)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (is_flamegraph_active_locked()) return false;
    flinging_ = false;
    focusing_ = false;
    const std::int64_t focal_ts = x_to_time_locked(focal_x_px);
    const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
    const double norm = std::clamp(static_cast<double>(focal_x_px - header_w_) / static_cast<double>(chart_w), 0.0, 1.0);
    const std::int64_t cur_span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
    const std::int64_t trace_span = std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const auto new_span = std::clamp(
        static_cast<std::int64_t>(static_cast<double>(cur_span) / static_cast<double>(scale_factor)),
        kMinZoomSpanNs, trace_span
    );
    view_start_ns_ = focal_ts - static_cast<std::int64_t>(norm * static_cast<double>(new_span));
    view_end_ns_ = view_start_ns_ + new_span;
    clamp_horizontal_view_locked();
    publish_window_snapshot_locked();
    if (camera_moved_significant_locked()) {
        mark_scene_changed_locked();
        return true;
    }
    return false;
}

bool TimelineController::zoom_by_factor(float factor) noexcept {
    if (factor <= 0.01f || !std::isfinite(factor)) return false;
    std::lock_guard<std::mutex> lock(mutex_);
    if (!has_timeline_bounds_ || is_flamegraph_active_locked()) return false;
    flinging_ = false;
    focusing_ = false;
    const std::int64_t cur_span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
    const std::int64_t trace_span = std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const std::int64_t center_ts = view_start_ns_ + (cur_span / 2);
    const auto new_span = std::clamp(
        static_cast<std::int64_t>(static_cast<double>(cur_span) / static_cast<double>(factor)),
        kMinZoomSpanNs, trace_span
    );
    view_start_ns_ = center_ts - (new_span / 2);
    view_end_ns_ = view_start_ns_ + new_span;
    clamp_horizontal_view_locked();
    publish_window_snapshot_locked();
    if (camera_moved_significant_locked()) {
        mark_scene_changed_locked();
        return true;
    }
    return false;
}

void TimelineController::reset_viewport() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    flinging_ = false;
    focusing_ = false;
    vel_x_px_s_ = 0.0f;
    vel_y_px_s_ = 0.0f;
    if (has_timeline_bounds_) {
        view_start_ns_ = trace_start_ns_;
        view_end_ns_ = std::max(trace_start_ns_ + kMinZoomSpanNs, trace_end_ns_);
    }
    scroll_y_ = 0.0f;
    clamp_view_locked();
    publish_window_snapshot_locked();
    if (camera_moved_significant_locked() ||
        view_start_ns_ != last_gen_view_start_ns_ ||
        view_end_ns_ != last_gen_view_end_ns_ ||
        scroll_y_ != last_gen_scroll_y_) {
        mark_scene_changed_locked();
    }
}

void TimelineController::focus_bug(std::int64_t ts_ns, std::int64_t dur_ns, std::int64_t track_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    const std::int64_t safe_dur = std::max<std::int64_t>(0, dur_ns);
    if (!has_timeline_bounds_) {
        const std::int64_t init_pad = std::max<std::int64_t>(safe_dur / 2, kMinFocusBugSpanNs / 2);
        trace_start_ns_ = ts_ns - init_pad;
        trace_end_ns_ = ts_ns + safe_dur + init_pad;
        has_timeline_bounds_ = true;
    }
    const std::int64_t trace_span = std::max(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const std::int64_t min_pad = (safe_dur < kMinFocusBugSpanNs)
        ? ((kMinFocusBugSpanNs - safe_dur) / 2)
        : std::max<std::int64_t>(safe_dur / 4, 2'500'000LL);
    const std::int64_t desired_span = std::min(trace_span, std::max(kMinFocusBugSpanNs, safe_dur + min_pad * 2));
    const std::int64_t center_ts = ts_ns + (safe_dur / 2);

    std::int64_t target_start = center_ts - (desired_span / 2);
    std::int64_t target_end = target_start + desired_span;
    if (target_start < trace_start_ns_) {
        target_start = trace_start_ns_;
        target_end = std::min(trace_end_ns_, target_start + desired_span);
    } else if (target_end > trace_end_ns_) {
        target_end = trace_end_ns_;
        target_start = std::max(trace_start_ns_, target_end - desired_span);
    }

    flinging_ = false;
    vel_x_px_s_ = 0.0f;
    vel_y_px_s_ = 0.0f;
    focusing_ = true;
    focus_progress_ = 0.0f;
    focus_from_start_ = view_start_ns_;
    focus_from_end_ = view_end_ns_;
    focus_to_start_ = target_start;
    focus_to_end_ = std::max(target_start + kMinZoomSpanNs, target_end);
    focus_from_y_ = scroll_y_;
    focus_to_y_ = scroll_y_;
    const bool ts_changed = (selected_ts_ns_ != ts_ns);
    selected_ts_ns_ = ts_ns;

    if (track_id >= 0 && track_layouts_ref_) {
        const float content_viewport_h = std::max(1.0f, viewport_h_ - ruler_h_ - jank_strip_h_ - sched_strip_h_);
        for (const auto& lay : *track_layouts_ref_) {
            if (lay.track_id == track_id) {
                const float centered_y = (lay.y_top + lay.height * 0.5f) - (content_viewport_h * 0.5f);
                focus_to_y_ = std::clamp(centered_y, 0.0f, max_vertical_scroll_locked());
                break;
            }
        }
    }
    publish_window_snapshot_locked();
    if (ts_changed ||
        focus_to_start_ != view_start_ns_ ||
        focus_to_end_ != view_end_ns_ ||
        std::fabs(focus_to_y_ - scroll_y_) >= static_cast<float>(kCameraChangeThresholdPx)) {
        mark_scene_changed_locked();
    }
}

bool TimelineController::on_fling(float velocity_x_px_s, float velocity_y_px_s) noexcept {
    if (input_locked_.load(std::memory_order_acquire) ||
        !std::isfinite(velocity_x_px_s) || !std::isfinite(velocity_y_px_s)) {
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    focusing_ = false;
    clamp_view_locked();
    const bool flame_mode = is_flamegraph_active_locked();
    const float max_scroll = max_vertical_scroll_locked();
    vel_x_px_s_ = flame_mode ? 0.0f : std::clamp(velocity_x_px_s, -12000.0f, 12000.0f);
    vel_y_px_s_ = std::clamp(velocity_y_px_s, -12000.0f, 12000.0f);
    if (!flame_mode && has_timeline_bounds_) {
        const std::int64_t span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
        const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
        if ((vel_x_px_s_ > 0.0f && view_start_ns_ <= trace_start_ns_) ||
            (vel_x_px_s_ < 0.0f && view_start_ns_ >= max_start)) {
            vel_x_px_s_ = 0.0f;
        }
    }
    if ((vel_y_px_s_ > 0.0f && scroll_y_ <= 0.0f) || (vel_y_px_s_ < 0.0f && scroll_y_ >= max_scroll)) {
        vel_y_px_s_ = 0.0f;
    }
    if (std::hypot(vel_x_px_s_, vel_y_px_s_) < kFlingStopSpeedPxS) {
        flinging_ = false;
        vel_x_px_s_ = 0.0f;
        vel_y_px_s_ = 0.0f;
        return false;
    }
    flinging_ = true;
    return true;
}

bool TimelineController::enqueue_scroll(float dx_px, float dy_px) noexcept {
    if (input_locked_.load(std::memory_order_acquire) || !std::isfinite(dx_px) || !std::isfinite(dy_px)) {
        return false;
    }
    // Wait-free fixed-point accumulation: ZERO mutex locks on Android's main thread.
    pending_scroll_dx_fp_.fetch_add(to_fixed_i64(static_cast<double>(dx_px), kPxFixedScale), std::memory_order_relaxed);
    pending_scroll_dy_fp_.fetch_add(to_fixed_i64(static_cast<double>(dy_px), kPxFixedScale), std::memory_order_relaxed);
    pending_has_fling_.store(false, std::memory_order_relaxed);
    // Wake the render thread only on the clean -> dirty edge to avoid redundant syscalls.
    return !input_dirty_.exchange(true, std::memory_order_acq_rel);
}

bool TimelineController::enqueue_pan(float dx_px, float dy_px) noexcept {
    return enqueue_scroll(-dx_px, -dy_px);
}

bool TimelineController::enqueue_pinch_zoom(float focal_x_px, float scale_factor) noexcept {
    if (input_locked_.load(std::memory_order_acquire) ||
        scale_factor <= 0.01f ||
        !std::isfinite(scale_factor) ||
        !std::isfinite(focal_x_px)) {
        return false;
    }
    const double log_scale = std::log(std::clamp(static_cast<double>(scale_factor), 0.05, 20.0));
    pending_zoom_log_fp_.fetch_add(to_fixed_i64(log_scale, kLogZoomFixedScale), std::memory_order_relaxed);
    pending_zoom_focus_x_fp_.store(to_fixed_i64(static_cast<double>(focal_x_px), kPxFixedScale), std::memory_order_relaxed);
    pending_has_zoom_.store(true, std::memory_order_release);
    pending_has_fling_.store(false, std::memory_order_relaxed);
    return !input_dirty_.exchange(true, std::memory_order_acq_rel);
}

bool TimelineController::enqueue_fling(float velocity_x_px_s, float velocity_y_px_s) noexcept {
    if (input_locked_.load(std::memory_order_acquire) ||
        !std::isfinite(velocity_x_px_s) ||
        !std::isfinite(velocity_y_px_s)) {
        return false;
    }
    const double vx = std::clamp(static_cast<double>(velocity_x_px_s), -12000.0, 12000.0);
    const double vy = std::clamp(static_cast<double>(velocity_y_px_s), -12000.0, 12000.0);
    pending_fling_vx_fp_.store(to_fixed_i64(vx, kPxFixedScale), std::memory_order_relaxed);
    pending_fling_vy_fp_.store(to_fixed_i64(vy, kPxFixedScale), std::memory_order_relaxed);
    pending_has_fling_.store(true, std::memory_order_release);
    return !input_dirty_.exchange(true, std::memory_order_acq_rel);
}

bool TimelineController::enqueue_area_select(int phase, float x_px, float y_px) noexcept {
    if (phase == 0) {
        if (input_locked_.load(std::memory_order_acquire) || !std::isfinite(x_px) || !std::isfinite(y_px)) {
            return false;
        }
        pending_area_start_x_fp_.store(to_fixed_i64(static_cast<double>(x_px), kPxFixedScale), std::memory_order_relaxed);
        pending_area_start_y_fp_.store(to_fixed_i64(static_cast<double>(y_px), kPxFixedScale), std::memory_order_relaxed);
        pending_area_has_move_.store(false, std::memory_order_relaxed);
        pending_area_finish_.store(false, std::memory_order_relaxed);
        pending_area_has_start_.store(true, std::memory_order_release);
    } else if (phase == 1) {
        if (input_locked_.load(std::memory_order_acquire) || !std::isfinite(x_px) || !std::isfinite(y_px)) {
            return false;
        }
        pending_area_move_x_fp_.store(to_fixed_i64(static_cast<double>(x_px), kPxFixedScale), std::memory_order_relaxed);
        pending_area_move_y_fp_.store(to_fixed_i64(static_cast<double>(y_px), kPxFixedScale), std::memory_order_relaxed);
        pending_area_has_move_.store(true, std::memory_order_release);
    } else if (phase == 2) {
        pending_area_finish_.store(true, std::memory_order_release);
    } else {
        pending_area_has_start_.store(false, std::memory_order_relaxed);
        pending_area_has_move_.store(false, std::memory_order_relaxed);
        pending_area_finish_.store(false, std::memory_order_relaxed);
        pending_area_clear_.store(true, std::memory_order_release);
    }
    return !input_dirty_.exchange(true, std::memory_order_acq_rel);
}

bool TimelineController::enqueue_selection(
    std::int32_t item_type, std::int64_t item_id, std::int64_t ts_ns
) noexcept {
    pending_sel_type_.store(item_type, std::memory_order_relaxed);
    pending_sel_id_.store(item_id, std::memory_order_relaxed);
    pending_sel_ts_ns_.store((item_type == proto::kHitNone) ? -1 : ts_ns, std::memory_order_relaxed);
    pending_has_selection_.store(true, std::memory_order_release);
    return !input_dirty_.exchange(true, std::memory_order_acq_rel);
}

bool TimelineController::has_pending_input() const noexcept {
    return input_dirty_.load(std::memory_order_acquire);
}

bool TimelineController::drain_pending_inputs() noexcept {
    if (!input_dirty_.exchange(false, std::memory_order_acq_rel)) {
        return false;
    }
    const bool cancel_req = pending_cancel_input_.exchange(false, std::memory_order_acq_rel);
    const bool has_sel = pending_has_selection_.exchange(false, std::memory_order_acq_rel);
    const std::int32_t sel_type = has_sel ? pending_sel_type_.load(std::memory_order_relaxed) : proto::kHitNone;
    const std::int64_t sel_id = has_sel ? pending_sel_id_.load(std::memory_order_relaxed) : -1;
    const std::int64_t sel_ts = has_sel ? pending_sel_ts_ns_.load(std::memory_order_relaxed) : -1;
    const std::int64_t dx_fp = pending_scroll_dx_fp_.exchange(0, std::memory_order_relaxed);
    const std::int64_t dy_fp = pending_scroll_dy_fp_.exchange(0, std::memory_order_relaxed);
    const bool has_zoom = pending_has_zoom_.exchange(false, std::memory_order_acq_rel);
    const std::int64_t zoom_log_fp = has_zoom ? pending_zoom_log_fp_.exchange(0, std::memory_order_relaxed) : 0;
    const std::int64_t zoom_fx_fp = has_zoom ? pending_zoom_focus_x_fp_.load(std::memory_order_relaxed) : 0;
    const bool has_fling = pending_has_fling_.exchange(false, std::memory_order_acq_rel);
    const std::int64_t fling_vx_fp = has_fling ? pending_fling_vx_fp_.load(std::memory_order_relaxed) : 0;
    const std::int64_t fling_vy_fp = has_fling ? pending_fling_vy_fp_.load(std::memory_order_relaxed) : 0;
    const bool area_clear = pending_area_clear_.exchange(false, std::memory_order_acq_rel);
    const bool area_start = pending_area_has_start_.exchange(false, std::memory_order_acq_rel);
    const std::int64_t area_sx_fp = area_start ? pending_area_start_x_fp_.load(std::memory_order_relaxed) : 0;
    const std::int64_t area_sy_fp = area_start ? pending_area_start_y_fp_.load(std::memory_order_relaxed) : 0;
    const bool area_move = pending_area_has_move_.exchange(false, std::memory_order_acq_rel);
    const std::int64_t area_mx_fp = area_move ? pending_area_move_x_fp_.load(std::memory_order_relaxed) : 0;
    const std::int64_t area_my_fp = area_move ? pending_area_move_y_fp_.load(std::memory_order_relaxed) : 0;
    const bool area_finish = pending_area_finish_.exchange(false, std::memory_order_acq_rel);
    const bool locked = input_locked_.load(std::memory_order_acquire);

    std::lock_guard<std::mutex> lock(mutex_);
    bool scene_changed = false;
    bool snapshot_changed = false;

    if (has_sel) {
        if (selected_type_ != sel_type || selected_id_ != sel_id || selected_ts_ns_ != sel_ts) {
            selected_type_ = sel_type;
            selected_id_ = sel_id;
            selected_ts_ns_ = sel_ts;
            scene_changed = true;
            snapshot_changed = true;
        }
    }

    if (area_clear) {
        if (area_active_ || area_dragging_) {
            area_active_ = false;
            area_dragging_ = false;
            scene_changed = true;
            snapshot_changed = true;
        }
    }

    if (cancel_req || locked) {
        flinging_ = false;
        vel_x_px_s_ = 0.0f;
        vel_y_px_s_ = 0.0f;
        area_dragging_ = false;
        publish_window_snapshot_locked();
        if (scene_changed) {
            mark_scene_changed_locked();
        }
        if (locked) {
            return scene_changed;
        }
    }

    const bool flame_mode = is_flamegraph_active_locked();
    if (dx_fp != 0 || dy_fp != 0) {
        const float dx_px = static_cast<float>(static_cast<double>(dx_fp) / kPxFixedScale);
        const float dy_px = static_cast<float>(static_cast<double>(dy_fp) / kPxFixedScale);
        if (!flinging_ && std::hypot(dx_px, dy_px) < kPanMicroJitterDeadbandPx) {
            // Ignore sub-0.5 px micro-jitter pan deltas when not actively flinging.
        } else {
            flinging_ = false;
            focusing_ = false;
            if (!flame_mode && dx_px != 0.0f) {
                const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
                const std::int64_t trace_span = has_timeline_bounds_
                    ? std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_)
                    : std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
                const std::int64_t span = std::clamp(view_end_ns_ - view_start_ns_, kMinZoomSpanNs, trace_span);
                const auto dt_ns = static_cast<std::int64_t>(
                    (static_cast<double>(dx_px) / static_cast<double>(chart_w)) * static_cast<double>(span)
                );
                const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
                view_start_ns_ = std::clamp(view_start_ns_ + dt_ns, trace_start_ns_, max_start);
                view_end_ns_ = view_start_ns_ + span;
            }
            if (dy_px != 0.0f) {
                scroll_y_ += dy_px;
                clamp_vertical_scroll_locked();
            }
            snapshot_changed = true;
        }
    }

    if (has_zoom && zoom_log_fp != 0 && !flame_mode) {
        const double log_scale = static_cast<double>(zoom_log_fp) / kLogZoomFixedScale;
        const double scale_factor = std::exp(std::clamp(log_scale, -4.0, 4.0));
        const float focal_x_px = static_cast<float>(static_cast<double>(zoom_fx_fp) / kPxFixedScale);
        if (std::isfinite(scale_factor) && scale_factor > 0.01) {
            flinging_ = false;
            focusing_ = false;
            const std::int64_t focal_ts = x_to_time_locked(focal_x_px);
            const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
            const double norm = std::clamp(
                static_cast<double>(focal_x_px - header_w_) / static_cast<double>(chart_w), 0.0, 1.0
            );
            const std::int64_t cur_span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
            const std::int64_t trace_span = std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
            const auto new_span = std::clamp(
                static_cast<std::int64_t>(static_cast<double>(cur_span) / scale_factor),
                kMinZoomSpanNs, trace_span
            );
            view_start_ns_ = focal_ts - static_cast<std::int64_t>(norm * static_cast<double>(new_span));
            view_end_ns_ = view_start_ns_ + new_span;
            clamp_horizontal_view_locked();
            snapshot_changed = true;
        }
    }

    if (snapshot_changed && camera_moved_significant_locked()) {
        scene_changed = true;
    }

    if (has_fling) {
        focusing_ = false;
        clamp_view_locked();
        const float max_scroll = max_vertical_scroll_locked();
        const float vx = static_cast<float>(static_cast<double>(fling_vx_fp) / kPxFixedScale);
        const float vy = static_cast<float>(static_cast<double>(fling_vy_fp) / kPxFixedScale);
        vel_x_px_s_ = flame_mode ? 0.0f : std::clamp(vx, -12000.0f, 12000.0f);
        vel_y_px_s_ = std::clamp(vy, -12000.0f, 12000.0f);
        if (!flame_mode && has_timeline_bounds_) {
            const std::int64_t span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
            const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
            if ((vel_x_px_s_ > 0.0f && view_start_ns_ <= trace_start_ns_) ||
                (vel_x_px_s_ < 0.0f && view_start_ns_ >= max_start)) {
                vel_x_px_s_ = 0.0f;
            }
        }
        if ((vel_y_px_s_ > 0.0f && scroll_y_ <= 0.0f) || (vel_y_px_s_ < 0.0f && scroll_y_ >= max_scroll)) {
            vel_y_px_s_ = 0.0f;
        }
        if (std::hypot(vel_x_px_s_, vel_y_px_s_) < kFlingStopSpeedPxS) {
            flinging_ = false;
            vel_x_px_s_ = 0.0f;
            vel_y_px_s_ = 0.0f;
        } else {
            flinging_ = true;
        }
    }

    if (area_start && !flame_mode) {
        const float sx = std::clamp(
            static_cast<float>(static_cast<double>(area_sx_fp) / kPxFixedScale),
            header_w_, viewport_w_
        );
        const float sy = static_cast<float>(static_cast<double>(area_sy_fp) / kPxFixedScale);
        area_active_ = true;
        area_dragging_ = true;
        area_x0_ = sx;
        area_x1_ = sx;
        area_y0_ = sy;
        area_y1_ = sy;
        scene_changed = true;
        snapshot_changed = true;
    }
    if (area_move && area_dragging_ && !flame_mode) {
        const float next_x1 = std::clamp(
            static_cast<float>(static_cast<double>(area_mx_fp) / kPxFixedScale),
            header_w_, viewport_w_
        );
        const float next_y1 = static_cast<float>(static_cast<double>(area_my_fp) / kPxFixedScale);
        if (std::fabs(next_x1 - area_x1_) >= static_cast<float>(kCameraChangeThresholdPx) ||
            std::fabs(next_y1 - area_y1_) >= static_cast<float>(kCameraChangeThresholdPx)) {
            area_x1_ = next_x1;
            area_y1_ = next_y1;
            scene_changed = true;
            snapshot_changed = true;
        }
    }
    if (area_finish) {
        const bool was_active = area_active_;
        const bool was_dragging = area_dragging_;
        area_dragging_ = false;
        if (std::fabs(area_x1_ - area_x0_) < 6.0f) {
            area_active_ = false;
        }
        if (was_active != area_active_ || was_dragging != area_dragging_) {
            snapshot_changed = true;
            if (was_active != area_active_) {
                scene_changed = true;
            }
        }
    }

    if (snapshot_changed) {
        publish_window_snapshot_locked();
    }
    if (scene_changed) {
        mark_scene_changed_locked();
    }
    return scene_changed;
}

bool TimelineController::step_physics(float dt_sec) noexcept {
    const float dt = std::clamp(dt_sec, 0.001f, 0.05f);
    const bool locked = input_locked_.load(std::memory_order_acquire);
    std::lock_guard<std::mutex> lock(mutex_);
    bool animating = false;
    bool snapshot_changed = false;
    bool scene_changed = false;

    if (focusing_) {
        focus_progress_ = std::min(1.0f, focus_progress_ + dt * 4.5f);
        const float u = 1.0f - focus_progress_;
        const float t = 1.0f - u * u * u;
        view_start_ns_ = focus_from_start_ + static_cast<std::int64_t>(static_cast<double>(focus_to_start_ - focus_from_start_) * t);
        view_end_ns_ = focus_from_end_ + static_cast<std::int64_t>(static_cast<double>(focus_to_end_ - focus_from_end_) * t);
        scroll_y_ = focus_from_y_ + (focus_to_y_ - focus_from_y_) * t;
        clamp_view_locked();
        snapshot_changed = true;
        const bool finished = (focus_progress_ >= 1.0f);
        if (camera_moved_significant_locked() ||
            (finished && (view_start_ns_ != last_gen_view_start_ns_ ||
                          view_end_ns_ != last_gen_view_end_ns_ ||
                          scroll_y_ != last_gen_scroll_y_))) {
            scene_changed = true;
        }
        if (finished) focusing_ = false; else animating = true;
    }

    if (locked) {
        flinging_ = false;
        vel_x_px_s_ = 0.0f;
        vel_y_px_s_ = 0.0f;
        if (snapshot_changed) {
            publish_window_snapshot_locked();
        }
        if (scene_changed) {
            mark_scene_changed_locked();
        }
        return animating;
    }

    if (flinging_) {
        const std::int64_t prev_start = view_start_ns_;
        const std::int64_t prev_end = view_end_ns_;
        const float prev_scroll_y = scroll_y_;

        if (!is_flamegraph_active_locked()) {
            const float chart_w = std::max(1.0f, viewport_w_ - header_w_);
            const std::int64_t trace_span = has_timeline_bounds_
                ? std::max<std::int64_t>(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_)
                : std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
            const std::int64_t span = std::clamp(view_end_ns_ - view_start_ns_, kMinZoomSpanNs, trace_span);
            const auto dt_ns = static_cast<std::int64_t>((static_cast<double>(-vel_x_px_s_ * dt) / static_cast<double>(chart_w)) * static_cast<double>(span));
            const std::int64_t max_start = std::max(trace_start_ns_, trace_end_ns_ - span);
            const std::int64_t next_start = view_start_ns_ + dt_ns;
            if (next_start <= trace_start_ns_) {
                view_start_ns_ = trace_start_ns_;
                if (vel_x_px_s_ > 0.0f) vel_x_px_s_ = 0.0f;
            } else if (next_start >= max_start) {
                view_start_ns_ = max_start;
                if (vel_x_px_s_ < 0.0f) vel_x_px_s_ = 0.0f;
            } else {
                view_start_ns_ = next_start;
            }
            view_end_ns_ = view_start_ns_ + span;
        } else {
            vel_x_px_s_ = 0.0f;
        }

        const float max_scroll = max_vertical_scroll_locked();
        const float next_scroll = scroll_y_ - vel_y_px_s_ * dt;
        if (next_scroll <= 0.0f) {
            scroll_y_ = 0.0f;
            vel_y_px_s_ = 0.0f;
        } else if (next_scroll >= max_scroll) {
            scroll_y_ = max_scroll;
            vel_y_px_s_ = 0.0f;
        } else {
            scroll_y_ = next_scroll;
        }

        if (view_start_ns_ != prev_start || view_end_ns_ != prev_end || scroll_y_ != prev_scroll_y) {
            snapshot_changed = true;
        }
        if (camera_moved_significant_locked()) {
            scene_changed = true;
        }

        const float decay = std::exp(-6.5f * dt);
        vel_x_px_s_ *= decay;
        vel_y_px_s_ *= decay;
        if (std::hypot(vel_x_px_s_, vel_y_px_s_) < kFlingStopSpeedPxS) {
            flinging_ = false;
            vel_x_px_s_ = 0.0f;
            vel_y_px_s_ = 0.0f;
        } else {
            animating = true;
        }
    }

    if (snapshot_changed) {
        publish_window_snapshot_locked();
    }
    if (scene_changed) {
        mark_scene_changed_locked();
    }
    return animating;
}

void TimelineController::start_area_select(float x_px, float y_px) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) return;
    std::lock_guard<std::mutex> lock(mutex_);
    if (is_flamegraph_active_locked()) return;
    const float cx = std::clamp(x_px, header_w_, viewport_w_);
    area_active_ = true;
    area_dragging_ = true;
    area_x0_ = cx; area_x1_ = cx;
    area_y0_ = y_px; area_y1_ = y_px;
    publish_window_snapshot_locked();
    mark_scene_changed_locked();
}

void TimelineController::update_area_select(float x_px, float y_px) noexcept {
    if (input_locked_.load(std::memory_order_acquire)) return;
    std::lock_guard<std::mutex> lock(mutex_);
    if (!area_dragging_) return;
    const float next_x1 = std::clamp(x_px, header_w_, viewport_w_);
    if (std::fabs(next_x1 - area_x1_) < static_cast<float>(kCameraChangeThresholdPx) &&
        std::fabs(y_px - area_y1_) < static_cast<float>(kCameraChangeThresholdPx)) {
        return;
    }
    area_x1_ = next_x1;
    area_y1_ = y_px;
    publish_window_snapshot_locked();
    mark_scene_changed_locked();
}

void TimelineController::finish_area_select() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    const bool was_active = area_active_;
    const bool was_dragging = area_dragging_;
    area_dragging_ = false;
    if (std::fabs(area_x1_ - area_x0_) < 6.0f) area_active_ = false;
    if (was_active != area_active_ || was_dragging != area_dragging_) {
        publish_window_snapshot_locked();
        if (was_active != area_active_) {
            mark_scene_changed_locked();
        }
    }
}

void TimelineController::clear_area_select() noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (!area_active_ && !area_dragging_) return;
    area_active_ = false;
    area_dragging_ = false;
    publish_window_snapshot_locked();
    mark_scene_changed_locked();
}

void TimelineController::focus_range(std::int64_t ts_start_ns, std::int64_t ts_end_ns, std::int64_t track_id) noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    if (ts_end_ns <= ts_start_ns) return;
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
    const std::int64_t trace_span = std::max(kMinZoomSpanNs, trace_end_ns_ - trace_start_ns_);
    const std::int64_t req_span = std::clamp(ts_end_ns - ts_start_ns, kMinZoomSpanNs, trace_span);
    std::int64_t target_start = ts_start_ns;
    std::int64_t target_end = target_start + req_span;
    if (target_start < trace_start_ns_) {
        target_start = trace_start_ns_;
        target_end = std::min(trace_end_ns_, target_start + req_span);
    } else if (target_end > trace_end_ns_) {
        target_end = trace_end_ns_;
        target_start = std::max(trace_start_ns_, target_end - req_span);
    }
    focus_to_start_ = target_start;
    focus_to_end_ = std::max(target_start + kMinZoomSpanNs, target_end);
    focus_from_y_ = scroll_y_;
    focus_to_y_ = scroll_y_;
    if (track_id >= 0 && track_layouts_ref_) {
        for (const auto& lay : *track_layouts_ref_) {
            if (lay.track_id == track_id) {
                focus_to_y_ = std::clamp(lay.y_top - 24.0f * density_, 0.0f, max_vertical_scroll_locked());
                break;
            }
        }
    }
    publish_window_snapshot_locked();
    if (focus_to_start_ != view_start_ns_ ||
        focus_to_end_ != view_end_ns_ ||
        std::fabs(focus_to_y_ - scroll_y_) >= static_cast<float>(kCameraChangeThresholdPx)) {
        mark_scene_changed_locked();
    }
}

HitResult TimelineController::hit_test(float x_px, float y_px) const {
    HitResult res{};
    HitSnapshot snap{};
    {
        // Zero-contention snapshot grab (< 0.05 ms): NEVER touches `mutex_` or Vulkan queue locks.
        std::lock_guard<std::mutex> hlock(hit_snapshot_mutex_);
        snap = hit_snapshot_;
    }
    if (!snap.raw_buffer || !snap.view.valid() ||
        y_px < snap.ruler_h || y_px > snap.viewport_h ||
        x_px < 0.0f || x_px > snap.viewport_w) {
        return res;
    }

    const float chart_w = std::max(1.0f, snap.viewport_w - snap.header_w);
    const std::int64_t span = std::max<std::int64_t>(1, snap.view_end_ns - snap.view_start_ns);
    auto time_to_x = [&](std::int64_t ts_ns) noexcept -> float {
        const double rel = static_cast<double>(ts_ns - snap.view_start_ns) / static_cast<double>(span);
        return snap.header_w + static_cast<float>(rel * static_cast<double>(chart_w));
    };
    auto x_to_time = [&](float px) noexcept -> std::int64_t {
        const double norm = static_cast<double>(px - snap.header_w) / static_cast<double>(chart_w);
        return snap.view_start_ns + static_cast<std::int64_t>(norm * static_cast<double>(span));
    };

    res.ts_ns = x_to_time(std::max(snap.header_w, x_px));

    if (snap.flame_mode) {
        const float top = snap.ruler_h + 4.0f * snap.density;
        const float row_h = kSliceRowHeightDp * snap.density;
        for (std::uint32_t i = 0; i < snap.view.header.flame_count; ++i) {
            const auto& f = snap.view.flames[i];
            const float rx = f.x_start * snap.viewport_w;
            const float rw = f.x_width * snap.viewport_w;
            const float ry = top + static_cast<float>(f.depth) * row_h - snap.scroll_y;
            if (ry + row_h < snap.ruler_h || ry > snap.viewport_h) continue;
            if (x_px >= rx && x_px <= rx + rw && y_px >= ry && y_px <= ry + row_h) {
                res.item_type = proto::kHitFlame;
                res.item_id = static_cast<std::int64_t>(i);
                return res;
            }
        }
        return res;
    }

    if (y_px >= snap.ruler_h && y_px <= snap.ruler_h + snap.jank_strip_h) {
        if (x_px < snap.header_w) return res;
        for (std::uint32_t i = 0; i < snap.view.header.jank_count; ++i) {
            const auto& j = snap.view.janks[i];
            const float x0 = time_to_x(j.ts_start_ns);
            const float x1 = std::max(x0 + 6.0f * snap.density, time_to_x(j.ts_start_ns + std::max<std::int64_t>(0, j.dur_ns)));
            if (x_px >= x0 && x_px <= x1) {
                res.item_type = proto::kHitJank;
                res.item_id = static_cast<std::int64_t>(i);
                res.ts_ns = j.ts_start_ns;
                return res;
            }
        }
        return res;
    }

    const float content_top = snap.ruler_h + snap.jank_strip_h;
    const float tracks_top = content_top + snap.sched_strip_h;
    if (snap.sched_strip_h > 0.0f && y_px >= content_top && y_px < tracks_top) {
        if (x_px < snap.header_w) return res;
        const float sched_row_h = kSchedRowHeightDp * snap.density;
        const int hit_row = static_cast<int>((y_px - content_top) / sched_row_h);
        if (hit_row >= 0 && static_cast<std::uint32_t>(hit_row) < snap.sched_cpu_rows) {
            const std::int32_t hit_cpu = snap.sched_cpu_ids[static_cast<std::size_t>(hit_row)];
            const std::uint32_t limit = std::min<std::uint32_t>(snap.view.header.sched_count, 20000u);
            for (std::uint32_t i = 0; i < limit; ++i) {
                const auto& sh = snap.view.scheds[i];
                if (sh.cpu != hit_cpu) continue;
                const float x0 = time_to_x(sh.ts_start_ns);
                const float x1 = std::max(x0 + 3.0f * snap.density, time_to_x(sh.ts_start_ns + std::max<std::int64_t>(0, sh.dur_ns)));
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

    if (!snap.track_layouts) {
        return res;
    }
    const auto& layouts = *snap.track_layouts;
    const float local_y = (y_px - tracks_top) + snap.scroll_y;
    const float row_h = kSliceRowHeightDp * snap.density;
    if (snap.header_w > 0.0f && x_px < snap.header_w) {
        for (const auto& lay : layouts) {
            if (local_y >= lay.y_top && local_y <= lay.y_top + lay.height) {
                res.item_type = proto::kHitTrackHeader;
                res.item_id = lay.track_id;
                res.track_id = lay.track_id;
                return res;
            }
        }
        return res;
    }

    std::int64_t best_dur = INT64_MAX;
    const float touch_min_w = 4.0f * snap.density;
    for (std::uint32_t i = 0; i < snap.view.header.slice_count; ++i) {
        const auto& sl = snap.view.slices[i];
        if (sl.track_index >= layouts.size()) continue;
        const auto& lay = layouts[sl.track_index];
        const float sy = lay.y_top + 2.0f * snap.density + static_cast<float>(sl.depth) * row_h;
        if (local_y < sy || local_y > sy + row_h) continue;
        const float x0 = time_to_x(sl.ts_start_ns);
        const float x1 = std::max(x0 + touch_min_w, time_to_x(sl.ts_start_ns + std::max<std::int64_t>(0, sl.dur_ns)));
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
    if (level < 40) return;
    std::lock_guard<std::mutex> lock(mutex_);
    scratch_x0_.clear(); scratch_x0_.shrink_to_fit();
    scratch_x1_.clear(); scratch_x1_.shrink_to_fit();
    scratch_visible_.clear(); scratch_visible_.shrink_to_fit();
    slice_id_to_index_.clear();
    utid_to_track_index_.clear();
}

void TimelineController::emit_line(
    float x0, float y0, float x1, float y1,
    std::uint32_t color_abgr, std::uint32_t flags, std::vector<GpuLineVertex>& out
) const {
    out.push_back(GpuLineVertex{ x0, y0, color_abgr, flags, 0.0f, 0.0f });
    out.push_back(GpuLineVertex{ x1, y1, color_abgr, flags, 0.0f, 0.0f });
}

void TimelineController::emit_clipped_line(
    float x0, float y0, float x1, float y1,
    float clip_left, float clip_top, float clip_right, float clip_bottom,
    std::uint32_t color_abgr, std::uint32_t flags, std::vector<GpuLineVertex>& out
) const {
    if (clip_right <= clip_left || clip_bottom <= clip_top) return;
    if (!clip_segment_2d(x0, y0, x1, y1, clip_left, clip_top, clip_right, clip_bottom)) return;
    emit_line(x0, y0, x1, y1, color_abgr, flags, out);
}

void TimelineController::emit_selection_outline(
    float x0, float y0, float x1, float y1,
    float clip_left, float clip_top, float clip_right, float clip_bottom,
    float density, std::vector<GpuLineVertex>& out
) const {
    const std::uint32_t gold = proto::argb_to_abgr(0xFFFBBF24u);
    const std::uint32_t white = proto::argb_to_abgr(0xFFFFFFFFu);
    const float off = std::max(1.0f, 0.75f * density);
    emit_clipped_line(x0 - off, y0 - off, x1 + off, y0 - off, clip_left, clip_top, clip_right, clip_bottom, gold, 0u, out);
    emit_clipped_line(x0 - off, y1 + off, x1 + off, y1 + off, clip_left, clip_top, clip_right, clip_bottom, gold, 0u, out);
    emit_clipped_line(x0 - off, y0 - off, x0 - off, y1 + off, clip_left, clip_top, clip_right, clip_bottom, gold, 0u, out);
    emit_clipped_line(x1 + off, y0 - off, x1 + off, y1 + off, clip_left, clip_top, clip_right, clip_bottom, gold, 0u, out);
    emit_clipped_line(x0, y0, x1, y0, clip_left, clip_top, clip_right, clip_bottom, white, 0u, out);
    emit_clipped_line(x0, y1, x1, y1, clip_left, clip_top, clip_right, clip_bottom, white, 0u, out);
    emit_clipped_line(x0, y0, x0, y1, clip_left, clip_top, clip_right, clip_bottom, white, 0u, out);
    emit_clipped_line(x1, y0, x1, y1, clip_left, clip_top, clip_right, clip_bottom, white, 0u, out);
}

void TimelineController::emit_timestamp_guide(
    std::int64_t ts_ns, float ruler_h, float clip_left, float clip_right,
    float viewport_h, float density,
    std::vector<cull::GpuRectInstance>& rects, std::vector<GpuLineVertex>& lines
) const {
    if (ts_ns < 0 || clip_right <= clip_left) return;
    const float gx = time_to_x_locked(ts_ns);
    if (gx < clip_left || gx > clip_right) return;
    const float glow = std::max(1.0f, 1.0f * density);
    emit_line(gx - glow, ruler_h, gx - glow, viewport_h, proto::argb_to_abgr(0x38FBBF24u), 0u, lines);
    emit_line(gx + glow, ruler_h, gx + glow, viewport_h, proto::argb_to_abgr(0x38FBBF24u), 0u, lines);
    emit_line(gx, ruler_h, gx, viewport_h, proto::argb_to_abgr(0xD8FBBF24u), 0u, lines);
    const float cap_w = std::max(4.0f, 6.0f * density);
    const float cap_h = std::max(3.0f, 4.0f * density);
    const float cx = std::clamp(gx - cap_w * 0.5f, clip_left, std::max(clip_left, clip_right - cap_w));
    rects.push_back(cull::GpuRectInstance{ cx, ruler_h - cap_h, cap_w, cap_h, proto::argb_to_abgr(0xFFFBBF24u), 0u, 1.0f, 0.0f });
}

void TimelineController::emit_text(
    const font::AtlasData& atlas, std::string_view text, float x, float y,
    float max_w, float glyph_h, std::uint32_t color_abgr, std::vector<GpuGlyphInstance>& out
) const {
    if (text.empty() || max_w < glyph_h * 0.75f) return;
    float cx = x;
    const float limit_x = x + max_w;
    std::size_t idx = 0;
    while (idx < text.size()) {
        const char ch = decode_utf8_to_ascii(text, idx);
        const auto& gm = font::glyph_for_char(atlas, ch);
        const float adv = gm.advance * glyph_h;
        if (cx + adv > limit_x) break;
        if (ch != ' ') {
            out.push_back(GpuGlyphInstance{ cx, y, glyph_h * 0.78f, glyph_h, gm.u0, gm.v0, gm.u1, gm.v1, color_abgr, 0u });
        }
        cx += adv;
    }
}

void TimelineController::emit_text_truncated(
    const font::AtlasData& atlas, std::string_view utf8_text, float x, float y,
    float max_w, float glyph_h, std::uint32_t color_abgr, std::vector<GpuGlyphInstance>& out
) const {
    if (utf8_text.empty() || max_w < glyph_h * 0.75f) return;
    char decoded[96];
    std::size_t len = 0, idx = 0;
    float total_w = 0.0f;
    while (idx < utf8_text.size() && len < sizeof(decoded)) {
        const char ch = decode_utf8_to_ascii(utf8_text, idx);
        decoded[len++] = ch;
        total_w += font::glyph_for_char(atlas, ch).advance * glyph_h;
    }
    const bool ellip = (total_w > max_w) || (idx < utf8_text.size());
    const float dot_w = font::glyph_for_char(atlas, '.').advance * glyph_h;
    const float limit_w = ellip ? std::max(0.0f, max_w - dot_w * 2.0f) : max_w;
    float cx = x;
    std::size_t emitted = 0;
    for (std::size_t i = 0; i < len; ++i) {
        const char ch = decoded[i];
        const auto& gm = font::glyph_for_char(atlas, ch);
        const float adv = gm.advance * glyph_h;
        if (cx - x + adv > limit_w) break;
        if (ch != ' ') {
            out.push_back(GpuGlyphInstance{ cx, y, glyph_h * 0.78f, glyph_h, gm.u0, gm.v0, gm.u1, gm.v1, color_abgr, 0u });
        }
        cx += adv;
        ++emitted;
    }
    if (ellip && emitted > 0 && (cx - x + dot_w * 2.0f) <= max_w + 0.5f) {
        const auto& gm = font::glyph_for_char(atlas, '.');
        for (int k = 0; k < 2; ++k) {
            out.push_back(GpuGlyphInstance{ cx, y, glyph_h * 0.78f, glyph_h, gm.u0, gm.v0, gm.u1, gm.v1, color_abgr, 0u });
            cx += dot_w;
        }
    }
}

void TimelineController::build_frame_geometry(
    const font::AtlasData& atlas, bool thermal_throttle, FrameGeometry& out
) {
    out.rects.clear();
    out.lines.clear();
    out.glyphs.clear();
    out.input_slice_count = 0;
    out.visible_slice_count = 0;
    out.coalesced_slice_count = 0;

    std::lock_guard<std::mutex> lock(mutex_);

    const std::uint32_t bg_ruler = proto::argb_to_abgr(0xFF111827u);
    const std::uint32_t bg_gutter = proto::argb_to_abgr(0xFF0E1525u);
    const std::uint32_t bg_gutter_alt = proto::argb_to_abgr(0xFF121C30u);
    const std::uint32_t bg_sched_even = proto::argb_to_abgr(0xFF0D1422u);
    const std::uint32_t bg_sched_odd = proto::argb_to_abgr(0xFF111A2Bu);
    const std::uint32_t bg_track_even = proto::argb_to_abgr(0xFF0A1019u);
    const std::uint32_t bg_track_odd = proto::argb_to_abgr(0xFF0E1521u);
    const std::uint32_t line_grid = proto::argb_to_abgr(0x36475569u);
    const std::uint32_t line_divider = proto::argb_to_abgr(0xAA2D3B4Fu);
    const std::uint32_t line_border = proto::argb_to_abgr(0xCC475569u);
    const std::uint32_t line_tick_major = proto::argb_to_abgr(0xFF64748Bu);
    const std::uint32_t line_tick_minor = proto::argb_to_abgr(0x88475569u);
    const std::uint32_t text_primary = proto::argb_to_abgr(0xFFF1F5F9u);
    const std::uint32_t text_muted = proto::argb_to_abgr(0xFF94A3B8u);
    const std::uint32_t text_dark = proto::argb_to_abgr(0xFF0B0F19u);
    const std::uint32_t color_jank = proto::argb_to_abgr(0xFFEF4444u);
    const std::uint32_t color_jank_text = proto::argb_to_abgr(0xFFFCD34Du);
    const std::uint32_t color_select = proto::argb_to_abgr(0x3838BDF8u);
    const std::uint32_t color_select_edge = proto::argb_to_abgr(0xFF38BDF8u);
    const std::uint32_t color_flow = proto::argb_to_abgr(0xCC22D3EEu);
    const std::uint32_t accent_blue = accent_color_abgr(static_cast<std::uint8_t>(TrackAccent::SchedBlue));
    const std::uint32_t accent_amber = accent_color_abgr(static_cast<std::uint8_t>(TrackAccent::JankAmber));
    const std::uint32_t accent_purple = accent_color_abgr(static_cast<std::uint8_t>(TrackAccent::StatePurple));
    const std::uint32_t accent_emerald = accent_color_abgr(static_cast<std::uint8_t>(TrackAccent::CounterEmerald));

    const float glyph_h = 11.5f * density_;
    const float row_h = kSliceRowHeightDp * density_;
    const float lod_px = thermal_throttle ? 2.25f : 1.5f;
    const float accent_w = std::max(3.0f, 3.5f * density_);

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
                std::uint32_t flags = (1u << 4) | (selected ? (1u << 2) : 0u) | (matched ? (1u << 0) : 0u);
                const float rect_w = std::max(1.5f, w - 1.0f);
                out.rects.push_back(cull::GpuRectInstance{ x, y, rect_w, h, proto::argb_to_abgr(f.color_rgba), flags, 2.0f, selected ? 2.0f : 0.0f });
                if (selected) {
                    emit_selection_outline(x, y, x + rect_w, y + h, 0.0f, ruler_h_, viewport_w_, viewport_h_, density_, out.lines);
                }
                if (w > 24.0f * density_ && h >= glyph_h * 0.8f) {
                    emit_text_truncated(atlas, view_.lookup_string(f.name_offset, f.name_len), x + 4.0f * density_, y + (h - glyph_h) * 0.42f, w - 8.0f * density_, glyph_h * 0.90f, text_dark, out.glyphs);
                }
                ++out.visible_slice_count;
            }
        } else {
            emit_text_truncated(atlas, view_.valid() ? "NO FLAMEGRAPH SAMPLES FOR CURRENT FILTER" : "NO TRACE LOADED - OPEN .PERFETTO-TRACE", 16.0f * density_, ruler_h_ + 28.0f * density_, viewport_w_ - 32.0f * density_, glyph_h, text_muted, out.glyphs);
        }
        out.rects.push_back(cull::GpuRectInstance{ 0.0f, 0.0f, viewport_w_, ruler_h_, bg_ruler, 0u, 0.0f, 0.0f });
        emit_line(0.0f, ruler_h_, viewport_w_, ruler_h_, line_border, 0u, out.lines);
        char header_buf[64];
        if (view_.valid() && view_.header.flame_count > 0u) {
            const int hn = std::snprintf(header_buf, sizeof(header_buf), "FLAMEGRAPH (%u)", view_.header.flame_count);
            emit_text(atlas, (hn > 0) ? std::string_view(header_buf, static_cast<std::size_t>(std::min(hn, 63))) : std::string_view("FLAMEGRAPH"), 12.0f * density_, (ruler_h_ - glyph_h) * 0.5f, viewport_w_ - 24.0f * density_, glyph_h, text_primary, out.glyphs);
        } else {
            emit_text(atlas, "FLAMEGRAPH", 12.0f * density_, (ruler_h_ - glyph_h) * 0.5f, viewport_w_ - 24.0f * density_, glyph_h, text_primary, out.glyphs);
        }
        return;
    }

    const float chart_left = header_w_;
    const float chart_right = viewport_w_;
    const float chart_w = std::max(1.0f, chart_right - chart_left);
    const float content_top = ruler_h_ + jank_strip_h_;
    const float tracks_top = content_top + sched_strip_h_;
    const std::int64_t span_ns = std::max<std::int64_t>(1, view_end_ns_ - view_start_ns_);
    const int tick_count = std::clamp(static_cast<int>(chart_w / (94.0f * density_)), 3, 12);

    const bool has_any_timeline_data = view_.valid() && (view_.header.track_count > 0u || view_.header.slice_count > 0u || view_.header.sched_count > 0u || view_.header.jank_count > 0u);
    static const std::vector<TrackLayout> kEmptyLayouts;
    const auto& track_layouts = track_layouts_ref_ ? *track_layouts_ref_ : kEmptyLayouts;

    struct SelectedSliceOverlay {
        bool valid = false;
        float x0 = 0.0f, y0 = 0.0f, w = 0.0f, h = 0.0f;
        std::uint32_t col = 0, gpu_flags = 0;
        bool is_instant = false;
        std::string_view label;
    };
    SelectedSliceOverlay sel_slice{};
    std::int64_t guide_ts_ns = selected_ts_ns_;

    if (has_any_timeline_data) {
        for (const auto& lay : track_layouts) {
            float sy = tracks_top + lay.y_top - scroll_y_;
            float sh = lay.height;
            const float divider_y = sy + sh;
            if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;
            out.rects.push_back(cull::GpuRectInstance{ chart_left, sy, chart_w, sh, (lay.track_index & 1u) ? bg_track_odd : bg_track_even, 0u, 0.0f, 0.0f });
            if (divider_y >= tracks_top && divider_y <= viewport_h_) {
                emit_line(chart_left, divider_y, chart_right, divider_y, line_divider, 0u, out.lines);
            }
        }
        for (int t = 0; t <= tick_count; ++t) {
            const float tx = chart_left + (chart_w * static_cast<float>(t)) / static_cast<float>(tick_count);
            emit_line(tx, tracks_top, tx, viewport_h_, line_grid, 0u, out.lines);
        }

        const std::uint32_t state_cnt = std::min<std::uint32_t>(view_.header.state_count, 20000u);
        for (std::uint32_t i = 0; i < state_cnt; ++i) {
            const auto& st = view_.states[i];
            const auto it = utid_to_track_index_.find(st.utid);
            if (it == utid_to_track_index_.end() || it->second >= track_layouts.size()) continue;
            const float x0 = time_to_x_locked(st.ts_start_ns);
            const float x1 = time_to_x_locked(st.ts_start_ns + std::max<std::int64_t>(0, st.dur_ns));
            if (x1 < chart_left || x0 > chart_right || (x1 - x0) < 0.75f) continue;
            const auto& lay = track_layouts[it->second];
            float sy = tracks_top + lay.y_top - scroll_y_ + lay.height - 4.0f * density_;
            float sh = 3.5f * density_;
            if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;
            const float cx0 = std::max(chart_left, x0), cx1 = std::min(chart_right, x1);
            out.rects.push_back(cull::GpuRectInstance{ cx0, sy, std::max(1.0f, cx1 - cx0), sh, thread_state_color_abgr(st.state_code), 0u, 0.0f, 0.0f });
        }

        const std::uint32_t sched_limit = std::min<std::uint32_t>(view_.header.sched_count, 20000u);
        if (sched_limit > 0u) {
            for (const auto& lay : track_layouts) {
                if (lay.accent != TrackAccent::SchedBlue) continue;
                float sy = tracks_top + lay.y_top - scroll_y_ + 3.0f * density_;
                float sh = std::max(4.0f, lay.height - 6.0f * density_);
                if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;
                const std::int32_t row_cpu = (lay.track_id <= -1000 && lay.track_id > -2000) ? static_cast<std::int32_t>(-(lay.track_id + 1000)) : -1;
                if (row_cpu < 0) continue;
                for (std::uint32_t i = 0; i < sched_limit; ++i) {
                    const auto& sh_ev = view_.scheds[i];
                    if (sh_ev.cpu != row_cpu) continue;
                    const float raw_x0 = time_to_x_locked(sh_ev.ts_start_ns);
                    const float raw_x1 = time_to_x_locked(sh_ev.ts_start_ns + std::max<std::int64_t>(0, sh_ev.dur_ns));
                    if (raw_x1 < chart_left || raw_x0 > chart_right || (raw_x1 - raw_x0) < 0.75f) continue;
                    const float cx0 = std::max(chart_left, raw_x0);
                    const float cx1 = std::min(chart_right, std::max(raw_x0 + 1.5f, raw_x1));
                    out.rects.push_back(cull::GpuRectInstance{ cx0, sy, std::max(1.5f, cx1 - cx0), sh, sched_fallback_color_abgr(sh_ev.cpu, sh_ev.color_rgba), 0u, 1.5f * density_, 0.0f });
                }
            }
        }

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
            cull::cull_intervals_x(scratch_x0_.data(), scratch_x1_.data(), sc, chart_left, chart_right, scratch_visible_);

            cull::CoalesceKeyBucket bucket{};
            for (std::uint32_t idx : scratch_visible_) {
                const auto& sl = view_.slices[idx];
                if (sl.track_index >= track_layouts.size()) continue;
                const auto& lay = track_layouts[sl.track_index];
                float sy = tracks_top + lay.y_top - scroll_y_ + 2.0f * density_ + static_cast<float>(sl.depth) * row_h;
                float sh = row_h - 1.5f * density_;
                if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;

                const float raw_x0 = scratch_x0_[idx], raw_x1 = scratch_x1_[idx];
                const float clipped_x0 = std::max(chart_left, raw_x0);
                const float clipped_x1 = std::min(chart_right, std::max(raw_x0 + 1.0f, raw_x1));
                const float w = clipped_x1 - clipped_x0;
                if (w <= 0.0f) continue;

                const bool selected = (selected_type_ == proto::kHitSlice && selected_id_ == sl.slice_id) ||
                                      (search_slice_id_ >= 0 && search_slice_id_ == sl.slice_id);
                const bool is_instant = (sl.flags & proto::kSliceFlagInstant) != 0u;
                std::uint32_t gpu_flags = 0u;
                if (sl.flags & proto::kSliceFlagJank) gpu_flags |= (1u << 0);
                if (sl.flags & proto::kSliceFlagError) gpu_flags |= (1u << 1);
                if (selected) gpu_flags |= (1u << 2);
                if (is_instant) gpu_flags |= (1u << 5);
                const std::uint32_t col = proto::argb_to_abgr(sl.color_rgba);

                if (selected) {
                    cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
                    sel_slice = { true, clipped_x0, sy, is_instant ? std::min(row_h * 0.5f, chart_right - clipped_x0) : std::max(2.0f, w), sh, col, gpu_flags, is_instant, view_.lookup_string(sl.name_offset, sl.name_len) };
                    guide_ts_ns = sl.ts_start_ns;
                    ++out.visible_slice_count;
                    continue;
                }
                if (!is_instant && w < lod_px) {
                    const std::uint64_t rkey = (static_cast<std::uint64_t>(sl.track_index) << 16) | sl.depth;
                    if (bucket.active && bucket.row_key == rkey && std::fabs(clipped_x0 - bucket.x1) <= 2.5f) {
                        bucket.x0 = std::min(bucket.x0, clipped_x0);
                        bucket.x1 = std::max(bucket.x1, clipped_x1);
                        bucket.flags |= gpu_flags;
                        ++bucket.count;
                        continue;
                    }
                    cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
                    bucket = { true, rkey, clipped_x0, clipped_x1, sy, sh, col, gpu_flags, 1u };
                    continue;
                }
                cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
                out.rects.push_back(cull::GpuRectInstance{ clipped_x0, sy, is_instant ? std::min(row_h * 0.5f, chart_right - clipped_x0) : std::max(1.5f, w), sh, col, gpu_flags, is_instant ? 0.0f : 2.0f * density_, 0.0f });
                if (!is_instant && w > 28.0f * density_ && sh >= glyph_h * 0.78f) {
                    emit_text_truncated(atlas, view_.lookup_string(sl.name_offset, sl.name_len), clipped_x0 + 4.0f * density_, sy + (sh - glyph_h) * 0.36f, w - 8.0f * density_, glyph_h * 0.88f, text_dark, out.glyphs);
                }
                ++out.visible_slice_count;
            }
            cull::flush_coalesce_bucket(bucket, out.rects, out.coalesced_slice_count);
        }

        if (view_.header.counter_count > 0) {
            std::unordered_map<std::uint32_t, std::pair<double, double>> min_max;
            for (std::uint32_t i = 0; i < view_.header.counter_count; ++i) {
                const auto& cp = view_.counters[i];
                auto it = min_max.find(cp.track_index);
                if (it == min_max.end()) min_max.emplace(cp.track_index, std::make_pair(cp.value, cp.value));
                else { it->second.first = std::min(it->second.first, cp.value); it->second.second = std::max(it->second.second, cp.value); }
            }
            std::unordered_map<std::uint32_t, std::pair<float, float>> prev_pt;
            const std::uint32_t counter_fill = (accent_emerald & 0x00FFFFFFu) | 0x3C000000u;
            for (std::uint32_t i = 0; i < view_.header.counter_count; ++i) {
                const auto& cp = view_.counters[i];
                if (cp.track_index >= track_layouts.size()) continue;
                const auto& lay = track_layouts[cp.track_index];
                const float sy = tracks_top + lay.y_top - scroll_y_;
                if (sy + lay.height < tracks_top || sy > viewport_h_) continue;
                const auto [vmin, vmax] = min_max[cp.track_index];
                const double norm = (vmax > vmin) ? (cp.value - vmin) / (vmax - vmin) : 0.5;
                const float px = time_to_x_locked(cp.ts_ns);
                const float py = sy + lay.height - 6.0f * density_ - static_cast<float>(norm) * (lay.height - 14.0f * density_);
                auto pit = prev_pt.find(cp.track_index);
                if (pit != prev_pt.end()) {
                    const float raw_ox = pit->second.first;
                    if (px >= chart_left && raw_ox <= chart_right && px > raw_ox) {
                        const float ox = std::max(chart_left, raw_ox), cx = std::min(chart_right, px);
                        const float trk_top = std::max(tracks_top, sy);
                        const float trk_bot = std::min(viewport_h_, sy + lay.height - 3.0f * density_);
                        float fill_y = pit->second.second, fill_h = (sy + lay.height - 4.0f * density_) - pit->second.second;
                        if (clip_vertical_rect(fill_y, fill_h, trk_top, trk_bot)) {
                            out.rects.push_back(cull::GpuRectInstance{ ox, fill_y, cx - ox, fill_h, counter_fill, 0u, 0.0f, 0.0f });
                        }
                        emit_clipped_line(ox, pit->second.second, cx, pit->second.second, chart_left, trk_top, chart_right, trk_bot, accent_emerald, 0u, out.lines);
                        if (px >= chart_left && px <= chart_right && py != pit->second.second) {
                            emit_clipped_line(cx, pit->second.second, cx, py, chart_left, trk_top, chart_right, trk_bot, accent_emerald, 0u, out.lines);
                        }
                    }
                }
                prev_pt[cp.track_index] = std::make_pair(px, py);
            }
        }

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
                if (s_out.track_index >= track_layouts.size() || s_in.track_index >= track_layouts.size()) continue;
                const float p0x = time_to_x_locked(s_out.ts_start_ns + s_out.dur_ns);
                const float p0y = tracks_top + track_layouts[s_out.track_index].y_top - scroll_y_ + (static_cast<float>(s_out.depth) + 0.5f) * row_h;
                const float p3x = time_to_x_locked(s_in.ts_start_ns);
                const float p3y = tracks_top + track_layouts[s_in.track_index].y_top - scroll_y_ + (static_cast<float>(s_in.depth) + 0.5f) * row_h;
                if ((p0x < chart_left && p3x < chart_left) || (p0x > chart_right && p3x > chart_right)) continue;
                if ((p0y < tracks_top && p3y < tracks_top) || (p0y > viewport_h_ && p3y > viewport_h_)) continue;
                const float dx = std::max(28.0f * density_, std::fabs(p3x - p0x) * 0.45f);
                float lx = p0x, ly = p0y;
                for (int s = 1; s <= segs; ++s) {
                    const float t = static_cast<float>(s) / static_cast<float>(segs), u = 1.0f - t;
                    const float bx = u * u * u * p0x + 3.0f * u * u * t * (p0x + dx) + 3.0f * u * t * t * (p3x - dx) + t * t * t * p3x;
                    const float by = u * u * u * p0y + 3.0f * u * u * t * p0y + 3.0f * u * t * t * p3y + t * t * t * p3y;
                    emit_clipped_line(lx, ly, bx, by, chart_left, tracks_top, chart_right, viewport_h_, color_flow, 1u, out.lines);
                    lx = bx; ly = by;
                }
            }
        }

        if (sel_slice.valid) {
            out.rects.push_back(cull::GpuRectInstance{ sel_slice.x0, sel_slice.y0, sel_slice.w, sel_slice.h, sel_slice.col, sel_slice.gpu_flags, sel_slice.is_instant ? 0.0f : 2.0f * density_, 2.0f * density_ });
            emit_selection_outline(sel_slice.x0, sel_slice.y0, sel_slice.x0 + sel_slice.w, sel_slice.y0 + sel_slice.h, chart_left, tracks_top, chart_right, viewport_h_, density_, out.lines);
            if (!sel_slice.is_instant && sel_slice.w > 28.0f * density_ && sel_slice.h >= glyph_h * 0.78f) {
                emit_text_truncated(atlas, sel_slice.label, sel_slice.x0 + 4.0f * density_, sel_slice.y0 + (sel_slice.h - glyph_h) * 0.36f, sel_slice.w - 8.0f * density_, glyph_h * 0.88f, text_dark, out.glyphs);
            }
        }
    } else {
        emit_text_truncated(atlas, view_.valid() ? "NO EVENTS IN CURRENT WINDOW" : "NO TRACE LOADED - OPEN .PERFETTO-TRACE", chart_left + 16.0f * density_, tracks_top + 28.0f * density_, chart_w - 32.0f * density_, glyph_h * 1.05f, text_muted, out.glyphs);
    }

    // Pinned FrameTimeline jank strip & CPU sched strip (clipped to [chart_left, chart_right]).
    out.rects.push_back(cull::GpuRectInstance{ chart_left, ruler_h_, chart_w, jank_strip_h_, bg_gutter, 0u, 0.0f, 0.0f });
    emit_line(chart_left, content_top, chart_right, content_top, line_border, 0u, out.lines);

    if (has_any_timeline_data && sched_cpu_rows_ > 0u && view_.header.sched_count > 0u) {
        const float sched_row_h = kSchedRowHeightDp * density_;
        for (std::uint32_t r = 0; r < sched_cpu_rows_; ++r) {
            const float ry = content_top + static_cast<float>(r) * sched_row_h;
            out.rects.push_back(cull::GpuRectInstance{ chart_left, ry, chart_w, sched_row_h, (r & 1u) ? bg_sched_odd : bg_sched_even, 0u, 0.0f, 0.0f });
            emit_line(chart_left, ry + sched_row_h, chart_right, ry + sched_row_h, line_grid, 0u, out.lines);
        }
        emit_line(chart_left, tracks_top, chart_right, tracks_top, line_border, 0u, out.lines);

        const std::uint32_t sched_limit = std::min<std::uint32_t>(view_.header.sched_count, 20000u);
        for (std::uint32_t i = 0; i < sched_limit; ++i) {
            const auto& sh = view_.scheds[i];
            const float raw_x0 = time_to_x_locked(sh.ts_start_ns);
            const float raw_x1 = time_to_x_locked(sh.ts_start_ns + std::max<std::int64_t>(0, sh.dur_ns));
            if (raw_x1 < chart_left || raw_x0 > chart_right || (raw_x1 - raw_x0) < 0.75f) continue;
            const int row_idx = sched_row_for_cpu_locked(sh.cpu);
            if (row_idx < 0) continue;
            const float ry = content_top + static_cast<float>(row_idx) * sched_row_h + 1.0f * density_;
            const float rh = std::max(2.0f, sched_row_h - 2.0f * density_);
            const float cx0 = std::max(chart_left, raw_x0);
            const float cx1 = std::min(chart_right, std::max(raw_x0 + 1.5f, raw_x1));
            const bool selected = (selected_type_ == proto::kHitSched && selected_id_ == static_cast<std::int64_t>(sh.utid));
            out.rects.push_back(cull::GpuRectInstance{ cx0, ry, std::max(1.5f, cx1 - cx0), rh, sched_fallback_color_abgr(sh.cpu, sh.color_rgba), selected ? (1u << 2) : 0u, 1.0f * density_, selected ? 1.5f * density_ : 0.0f });
            if (selected) {
                emit_selection_outline(cx0, ry, cx1, ry + rh, chart_left, content_top, chart_right, tracks_top, density_, out.lines);
                if (guide_ts_ns < 0) guide_ts_ns = sh.ts_start_ns;
            }
        }
    }

    const float jank_lbl_h = std::min(glyph_h * 0.78f, jank_strip_h_ - 4.0f * density_);
    const float jank_lbl_y = ruler_h_ + (jank_strip_h_ - jank_lbl_h) * 0.48f;
    if (has_any_timeline_data) {
        for (std::uint32_t i = 0; i < view_.header.jank_count; ++i) {
            const auto& j = view_.janks[i];
            const float x0 = time_to_x_locked(j.ts_start_ns);
            const float x1 = std::max(x0 + 4.0f * density_, time_to_x_locked(j.ts_start_ns + std::max<std::int64_t>(0, j.dur_ns)));
            if (x1 < chart_left || x0 > chart_right) continue;
            const float cx0 = std::max(chart_left, x0), cx1 = std::min(chart_right, x1);
            const float cw = std::max(2.0f, cx1 - cx0);
            const float jy = ruler_h_ + 2.0f * density_, jh = std::max(4.0f, jank_strip_h_ - 4.0f * density_);
            const bool selected = (selected_type_ == proto::kHitJank && selected_id_ == static_cast<std::int64_t>(i));
            out.rects.push_back(cull::GpuRectInstance{ cx0, jy, cw, jh, jank_color_abgr(j), (1u << 0) | (selected ? (1u << 2) : 0u), 2.0f * density_, selected ? 2.0f * density_ : 0.0f });
            if (selected) {
                emit_selection_outline(cx0, jy, cx0 + cw, jy + jh, chart_left, ruler_h_, chart_right, content_top, density_, out.lines);
                guide_ts_ns = j.ts_start_ns;
            }
            if (cw >= 24.0f * density_) {
                emit_text(atlas, jank_short_label(j.jank_mask), cx0 + 3.0f * density_, jank_lbl_y, cw - 6.0f * density_, jank_lbl_h, text_dark, out.glyphs);
            }
            emit_line(cx0, content_top, cx0, viewport_h_, (color_jank & 0x00FFFFFFu) | 0x24000000u, 0u, out.lines);
        }
    }

    // Crisp Top Time Ruler (34.0f * density) with major/minor ticks, relative timestamps,
    // and live pan/zoom/tracks HUD pill rendered purely in Vulkan (zero JNI/Compose chatter).
    out.rects.push_back(cull::GpuRectInstance{ chart_left, 0.0f, chart_w, ruler_h_, bg_ruler, 0u, 0.0f, 0.0f });
    emit_line(chart_left, ruler_h_, chart_right, ruler_h_, line_border, 0u, out.lines);
    char tick_buf[40];
    const float major_tick_h = 9.0f * density_, minor_tick_h = 4.5f * density_;
    const float ruler_lbl_h = glyph_h * 0.84f;
    const float ruler_lbl_y = std::max(2.0f * density_, (ruler_h_ - major_tick_h - ruler_lbl_h) * 0.55f);

    const bool show_hud_pill = (has_any_timeline_data || has_timeline_bounds_) &&
                               chart_w > 110.0f * density_;
    float pill_x = chart_right;
    float pill_y = 0.0f;
    float pill_w = 0.0f;
    float pill_h = 0.0f;
    float pill_pad_x = 6.0f * density_;
    float hud_lbl_h = glyph_h * 0.80f;
    char hud_buf[112]{};
    std::string_view hud_sv{};

    if (show_hud_pill) {
        const std::size_t total_tracks = std::max<std::size_t>(total_track_count_, track_layouts.size());
        std::size_t first_vis = 0;
        std::size_t last_vis = 0;
        for (const auto& lay : track_layouts) {
            const float sy = tracks_top + lay.y_top - scroll_y_;
            if (sy + lay.height > tracks_top && sy < viewport_h_) {
                const std::size_t idx1 = static_cast<std::size_t>(lay.track_index) + 1u;
                if (first_vis == 0 || idx1 < first_vis) first_vis = idx1;
                if (idx1 > last_vis) last_vis = idx1;
            }
        }

        char span_buf[24]{};
        char start_buf[32]{};
        char end_buf[32]{};
        const std::string_view span_sv = format_span_compact(span_ns, span_buf, sizeof(span_buf));
        const std::string_view start_sv = format_time_tick(view_start_ns_ - trace_start_ns_, span_ns, start_buf, sizeof(start_buf));
        const std::string_view end_sv = format_time_tick(view_end_ns_ - trace_start_ns_, span_ns, end_buf, sizeof(end_buf));

        const float max_pill_w = chart_w * 0.72f;
        const float max_text_w = std::max(0.0f, max_pill_w - pill_pad_x * 2.0f);

        int hn = 0;
        if (first_vis > 0 && total_tracks > 0) {
            hn = std::snprintf(
                hud_buf, sizeof(hud_buf), "Span: %.*s | %.*s..%.*s | Tracks %zu-%zu/%zu",
                static_cast<int>(span_sv.size()), span_sv.data(),
                static_cast<int>(start_sv.size()), start_sv.data(),
                static_cast<int>(end_sv.size()), end_sv.data(),
                first_vis, last_vis, total_tracks
            );
        } else if (total_tracks > 0) {
            hn = std::snprintf(
                hud_buf, sizeof(hud_buf), "Span: %.*s | %.*s..%.*s | Tracks 0/%zu",
                static_cast<int>(span_sv.size()), span_sv.data(),
                static_cast<int>(start_sv.size()), start_sv.data(),
                static_cast<int>(end_sv.size()), end_sv.data(),
                total_tracks
            );
        } else {
            hn = std::snprintf(
                hud_buf, sizeof(hud_buf), "Span: %.*s | %.*s..%.*s",
                static_cast<int>(span_sv.size()), span_sv.data(),
                static_cast<int>(start_sv.size()), start_sv.data(),
                static_cast<int>(end_sv.size()), end_sv.data()
            );
        }

        if (hn > 0) {
            hud_sv = std::string_view(hud_buf, static_cast<std::size_t>(std::min(hn, static_cast<int>(sizeof(hud_buf) - 1))));
            float hud_text_w = measure_ascii_text(atlas, hud_sv, hud_lbl_h);
            if (hud_text_w > max_text_w) {
                hn = std::snprintf(
                    hud_buf, sizeof(hud_buf), "Span: %.*s | %.*s..%.*s",
                    static_cast<int>(span_sv.size()), span_sv.data(),
                    static_cast<int>(start_sv.size()), start_sv.data(),
                    static_cast<int>(end_sv.size()), end_sv.data()
                );
                hud_sv = (hn > 0)
                    ? std::string_view(hud_buf, static_cast<std::size_t>(std::min(hn, static_cast<int>(sizeof(hud_buf) - 1))))
                    : std::string_view{};
                hud_text_w = measure_ascii_text(atlas, hud_sv, hud_lbl_h);
            }
            if (hud_text_w > max_text_w) {
                hn = std::snprintf(
                    hud_buf, sizeof(hud_buf), "%.*s..%.*s",
                    static_cast<int>(start_sv.size()), start_sv.data(),
                    static_cast<int>(end_sv.size()), end_sv.data()
                );
                hud_sv = (hn > 0)
                    ? std::string_view(hud_buf, static_cast<std::size_t>(std::min(hn, static_cast<int>(sizeof(hud_buf) - 1))))
                    : std::string_view{};
                hud_text_w = measure_ascii_text(atlas, hud_sv, hud_lbl_h);
            }
            if (hud_text_w > max_text_w) {
                hud_sv = span_sv;
                hud_text_w = measure_ascii_text(atlas, hud_sv, hud_lbl_h);
            }
            if (!hud_sv.empty() && hud_text_w > 0.0f) {
                pill_w = std::min(max_pill_w, hud_text_w + pill_pad_x * 2.0f);
                pill_h = std::min(ruler_h_ - 6.0f * density_, hud_lbl_h + 7.0f * density_);
                pill_x = chart_right - pill_w - 4.0f * density_;
                pill_y = std::max(2.0f * density_, (ruler_h_ - major_tick_h - pill_h) * 0.50f);
            }
        }
    }

    const float tick_label_limit = (pill_w > 0.0f) ? (pill_x - 4.0f * density_) : chart_right;
    for (int t = 0; t <= tick_count; ++t) {
        const float tx = chart_left + (chart_w * static_cast<float>(t)) / static_cast<float>(tick_count);
        const std::int64_t ts = view_start_ns_ + (span_ns * t) / tick_count;
        emit_line(tx, ruler_h_ - major_tick_h, tx, ruler_h_, line_tick_major, 0u, out.lines);
        const float avail_w = std::max(0.0f, tick_label_limit - (tx + 3.0f * density_));
        if (avail_w > ruler_lbl_h * 1.4f) {
            emit_text(atlas, format_time_tick(ts - trace_start_ns_, span_ns, tick_buf, sizeof(tick_buf)), tx + 3.0f * density_, ruler_lbl_y, std::min(88.0f * density_, avail_w), ruler_lbl_h, text_primary, out.glyphs);
        }
        if (t < tick_count) {
            const float step_w = chart_w / static_cast<float>(tick_count);
            if (step_w >= 48.0f * density_) {
                for (int m = 1; m <= 3; ++m) {
                    const float mx = tx + (step_w * static_cast<float>(m)) * 0.25f;
                    emit_line(mx, ruler_h_ - minor_tick_h, mx, ruler_h_, line_tick_minor, 0u, out.lines);
                }
            }
        }
    }

    if (pill_w > 0.0f && !hud_sv.empty()) {
        const std::uint32_t pill_bg = proto::argb_to_abgr(0xDC0F172Au);
        const std::uint32_t pill_border = proto::argb_to_abgr(0x9938BDF8u);
        const std::uint32_t pill_text = proto::argb_to_abgr(0xFFE0F2FEu);
        out.rects.push_back(cull::GpuRectInstance{ pill_x, pill_y, pill_w, pill_h, pill_bg, 0u, 4.0f * density_, 0.0f });
        emit_line(pill_x, pill_y, pill_x + pill_w, pill_y, pill_border, 0u, out.lines);
        emit_line(pill_x, pill_y + pill_h, pill_x + pill_w, pill_y + pill_h, pill_border, 0u, out.lines);
        emit_line(pill_x, pill_y, pill_x, pill_y + pill_h, pill_border, 0u, out.lines);
        emit_line(pill_x + pill_w, pill_y, pill_x + pill_w, pill_y + pill_h, pill_border, 0u, out.lines);
        const float text_y = pill_y + std::max(0.0f, (pill_h - hud_lbl_h) * 0.48f);
        emit_text(atlas, hud_sv, pill_x + pill_pad_x, text_y, std::max(0.0f, pill_w - pill_pad_x * 2.0f), hud_lbl_h, pill_text, out.glyphs);
    }

    if (guide_ts_ns >= 0) {
        emit_timestamp_guide(guide_ts_ns, ruler_h_, chart_left, chart_right, viewport_h_, density_, out.rects, out.lines);
    }

    if (area_active_) {
        const float ax0 = std::clamp(std::min(area_x0_, area_x1_), chart_left, chart_right);
        const float ax1 = std::clamp(std::max(area_x0_, area_x1_), chart_left, chart_right);
        const float ay0 = std::max(content_top, std::min(area_y0_, area_y1_));
        const float ay1 = std::min(viewport_h_, std::max(area_y0_, area_y1_));
        if (ax1 > ax0 && ay1 > ay0) {
            out.rects.push_back(cull::GpuRectInstance{ ax0, ay0, std::max(1.0f, ax1 - ax0), std::max(1.0f, ay1 - ay0), color_select, (1u << 2), 0.0f, 1.5f * density_ });
            emit_line(ax0, ruler_h_, ax0, viewport_h_, color_select_edge, 0u, out.lines);
            emit_line(ax1, ruler_h_, ax1, viewport_h_, color_select_edge, 0u, out.lines);
        }
    }

    // Sticky Left Track-Label Gutter drawn LAST so timeline bars never overlap labels.
    if (track_gutter_visible_ && header_w_ > 0.0f) {
        const float lbl_x = accent_w + 5.0f * density_;
        const float lbl_max_w = std::max(0.0f, header_w_ - lbl_x - 4.0f * density_);
        out.rects.push_back(cull::GpuRectInstance{ 0.0f, ruler_h_, header_w_, viewport_h_ - ruler_h_, bg_gutter, 0u, 0.0f, 0.0f });

        for (const auto& lay : track_layouts) {
            float sy = tracks_top + lay.y_top - scroll_y_, sh = lay.height;
            const float raw_top = sy, divider_y = sy + sh;
            if (!clip_vertical_rect(sy, sh, tracks_top, viewport_h_)) continue;
            out.rects.push_back(cull::GpuRectInstance{ 0.0f, sy, header_w_, sh, (lay.track_index & 1u) ? bg_gutter_alt : bg_gutter, 0u, 0.0f, 0.0f });
            out.rects.push_back(cull::GpuRectInstance{ 0.0f, sy, accent_w, sh, accent_color_abgr(static_cast<std::uint8_t>(lay.accent)), 0u, 0.0f, 0.0f });
            if (lay.has_thread_states && sh >= 10.0f * density_) {
                const float st_h = std::min(4.0f * density_, sh * 0.25f);
                out.rects.push_back(cull::GpuRectInstance{ 0.0f, sy + sh - st_h, accent_w, st_h, accent_purple, 0u, 0.0f, 0.0f });
            }
            if (divider_y >= tracks_top && divider_y <= viewport_h_) {
                emit_line(0.0f, divider_y, header_w_, divider_y, line_divider, 0u, out.lines);
            }
            const float track_lbl_h = glyph_h * 0.88f;
            const float label_y = raw_top + std::min(6.0f * density_, std::max(2.0f * density_, (lay.height - track_lbl_h) * 0.48f));
            if (label_y >= tracks_top && label_y + track_lbl_h <= viewport_h_) {
                const auto& tr = view_.tracks[lay.track_index];
                emit_text_truncated(atlas, view_.lookup_string(tr.name_offset, tr.name_len), lbl_x, label_y, lbl_max_w, track_lbl_h, text_primary, out.glyphs);
            }
        }

        if (sched_cpu_rows_ > 0u) {
            const float sched_row_h = kSchedRowHeightDp * density_;
            const float cpu_glyph_h = std::min(glyph_h * 0.72f, sched_row_h - 2.0f * density_);
            char cpu_lbl[16];
            for (std::uint32_t r = 0; r < sched_cpu_rows_; ++r) {
                const float ry = content_top + static_cast<float>(r) * sched_row_h;
                out.rects.push_back(cull::GpuRectInstance{ 0.0f, ry, header_w_, sched_row_h, (r & 1u) ? bg_gutter_alt : bg_gutter, 0u, 0.0f, 0.0f });
                out.rects.push_back(cull::GpuRectInstance{ 0.0f, ry, accent_w, sched_row_h, accent_blue, 0u, 0.0f, 0.0f });
                const int cn = std::snprintf(cpu_lbl, sizeof(cpu_lbl), "CPU %d", sched_cpu_ids_[r]);
                if (cn > 0) {
                    emit_text_truncated(atlas, std::string_view(cpu_lbl, static_cast<std::size_t>(std::min(cn, 15))), lbl_x, ry + (sched_row_h - cpu_glyph_h) * 0.45f, lbl_max_w, cpu_glyph_h, text_muted, out.glyphs);
                }
                emit_line(0.0f, ry + sched_row_h, header_w_, ry + sched_row_h, line_grid, 0u, out.lines);
            }
            emit_line(0.0f, tracks_top, header_w_, tracks_top, line_border, 0u, out.lines);
        }

        out.rects.push_back(cull::GpuRectInstance{ 0.0f, ruler_h_, header_w_, jank_strip_h_, bg_gutter_alt, 0u, 0.0f, 0.0f });
        out.rects.push_back(cull::GpuRectInstance{ 0.0f, ruler_h_, accent_w, jank_strip_h_, accent_amber, 0u, 0.0f, 0.0f });
        emit_line(0.0f, content_top, header_w_, content_top, line_border, 0u, out.lines);
        char jank_hdr[32];
        if (view_.valid() && view_.header.jank_count > 0u) std::snprintf(jank_hdr, sizeof(jank_hdr), "JANKS (%u)", view_.header.jank_count);
        else std::snprintf(jank_hdr, sizeof(jank_hdr), "JANKS");
        emit_text_truncated(atlas, jank_hdr, lbl_x, jank_lbl_y, lbl_max_w, jank_lbl_h, (view_.valid() && view_.header.jank_count > 0u) ? color_jank_text : text_muted, out.glyphs);

        out.rects.push_back(cull::GpuRectInstance{ 0.0f, 0.0f, header_w_, ruler_h_, bg_ruler, 0u, 0.0f, 0.0f });
        emit_line(0.0f, ruler_h_, header_w_, ruler_h_, line_border, 0u, out.lines);
        emit_text_truncated(atlas, "TRACKS", lbl_x, ruler_lbl_y, lbl_max_w, ruler_lbl_h, text_muted, out.glyphs);
        emit_line(header_w_, 0.0f, header_w_, viewport_h_, line_border, 0u, out.lines);
    }
}

bool TimelineController::has_active_animation() const noexcept {
    std::lock_guard<std::mutex> lock(mutex_);
    return input_locked_.load(std::memory_order_acquire) ? focusing_ : (flinging_ || focusing_ || area_dragging_);
}

bool TimelineController::needs_viewport_refresh_locked() const noexcept {
    if (view_mode_ != proto::kViewModeTimeline || buffer_is_flamegraph_only_) return false;
    if (!has_cached_window_ || !view_.valid()) return true;
    const std::int64_t uploaded_span = std::max<std::int64_t>(kMinZoomSpanNs, uploaded_end_ns_ - uploaded_start_ns_);
    const std::int64_t edge_margin = static_cast<std::int64_t>(static_cast<double>(uploaded_span) * 0.15);
    if ((view_start_ns_ < uploaded_start_ns_ + edge_margin && uploaded_start_ns_ > trace_start_ns_) ||
        (view_end_ns_ > uploaded_end_ns_ - edge_margin && uploaded_end_ns_ < trace_end_ns_)) return true;
    const std::int64_t cur_span = std::max<std::int64_t>(kMinZoomSpanNs, view_end_ns_ - view_start_ns_);
    const double ratio = static_cast<double>(cur_span) / static_cast<double>(std::max<std::int64_t>(kMinZoomSpanNs, uploaded_ref_span_ns_));
    const bool covers_full_trace = (uploaded_start_ns_ <= trace_start_ns_) && (uploaded_end_ns_ >= trace_end_ns_);
    if (ratio < 0.77 || (ratio > 1.30 && !covers_full_trace)) return true;
    const float canvas_h = std::max(1.0f, viewport_h_ - ruler_h_);
    return total_content_h_ > canvas_h && std::fabs(scroll_y_ - uploaded_scroll_y_) > 0.35f * viewport_h_;
}

bool TimelineController::needs_viewport_refresh() const noexcept {
    if (input_locked_.load(std::memory_order_acquire)) return false;
    std::lock_guard<std::mutex> lock(mutex_);
    return needs_viewport_refresh_locked();
}

bool TimelineController::needs_viewport_refresh_fast() const noexcept {
    if (input_locked_.load(std::memory_order_acquire)) return false;
    return needs_refresh_cached_.load(std::memory_order_acquire);
}

ViewportWindow TimelineController::get_viewport_window() const noexcept {
    ViewportWindow w{};
    std::lock_guard<std::mutex> lock(mutex_);
    w.view_start_ns = view_start_ns_;
    w.view_end_ns = view_end_ns_;
    w.scroll_y_px = scroll_y_;
    if (area_active_) {
        w.area_start_ns = x_to_time_locked(std::min(area_x0_, area_x1_));
        w.area_end_ns = x_to_time_locked(std::max(area_x0_, area_x1_));
    }
    w.needs_refresh = !input_locked_.load(std::memory_order_acquire) && needs_viewport_refresh_locked();
    return w;
}

ViewportWindow TimelineController::get_viewport_window_fast() const noexcept {
    ViewportWindow w{};
    const bool locked = input_locked_.load(std::memory_order_acquire);
    for (int attempt = 0; attempt < 16; ++attempt) {
        const std::uint64_t seq0 = window_seq_.load(std::memory_order_acquire);
        if ((seq0 & 1u) != 0u) {
            continue;
        }
        const std::int64_t vs = snap_view_start_ns_.load(std::memory_order_relaxed);
        const std::int64_t ve = snap_view_end_ns_.load(std::memory_order_relaxed);
        const std::uint32_t sb = snap_scroll_y_bits_.load(std::memory_order_relaxed);
        const std::int64_t as = snap_area_start_ns_.load(std::memory_order_relaxed);
        const std::int64_t ae = snap_area_end_ns_.load(std::memory_order_relaxed);
        const bool nr = snap_needs_refresh_.load(std::memory_order_relaxed);
        std::atomic_thread_fence(std::memory_order_acquire);
        const std::uint64_t seq1 = window_seq_.load(std::memory_order_relaxed);
        if (seq0 == seq1) {
            w.view_start_ns = vs;
            w.view_end_ns = ve;
            std::memcpy(&w.scroll_y_px, &sb, sizeof(w.scroll_y_px));
            w.area_start_ns = as;
            w.area_end_ns = ae;
            w.needs_refresh = !locked && nr;
            return w;
        }
    }
    w.view_start_ns = snap_view_start_ns_.load(std::memory_order_relaxed);
    w.view_end_ns = snap_view_end_ns_.load(std::memory_order_relaxed);
    const std::uint32_t sb = snap_scroll_y_bits_.load(std::memory_order_relaxed);
    std::memcpy(&w.scroll_y_px, &sb, sizeof(w.scroll_y_px));
    w.area_start_ns = snap_area_start_ns_.load(std::memory_order_relaxed);
    w.area_end_ns = snap_area_end_ns_.load(std::memory_order_relaxed);
    w.needs_refresh = !locked && needs_refresh_cached_.load(std::memory_order_acquire);
    return w;
}

std::int64_t TimelineController::view_start_ns() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return view_start_ns_; }
std::int64_t TimelineController::view_end_ns() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return view_end_ns_; }
float TimelineController::scroll_y_px() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return scroll_y_; }
float TimelineController::gutter_width_px() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return header_w_; }
std::int32_t TimelineController::view_mode() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return view_mode_; }
std::uint32_t TimelineController::track_count() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return view_.valid() ? view_.header.track_count : 0u; }
std::uint32_t TimelineController::slice_count() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return view_.valid() ? view_.header.slice_count : 0u; }
std::uint32_t TimelineController::flame_count() const noexcept { std::lock_guard<std::mutex> lock(mutex_); return view_.valid() ? view_.header.flame_count : 0u; }
bool TimelineController::is_dirty() const noexcept { return dirty_.load(std::memory_order_acquire); }
bool TimelineController::consume_dirty() noexcept { return dirty_.exchange(false, std::memory_order_acq_rel); }
void TimelineController::mark_dirty() noexcept { dirty_.store(true, std::memory_order_release); }
std::uint64_t TimelineController::scene_generation() const noexcept { return scene_generation_.load(std::memory_order_acquire); }
void TimelineController::bump_scene_generation() noexcept {
    scene_generation_.fetch_add(1u, std::memory_order_release);
    dirty_.store(true, std::memory_order_release);
}

} // namespace ptbf::timeline
