#ifndef PTBUGFINDER_ADPF_ARR_MANAGER_HPP
#define PTBUGFINDER_ADPF_ARR_MANAGER_HPP

#include <android/native_window.h>
#include <cstddef>
#include <cstdint>

namespace ptbf::pacing {

struct APerformanceHintManager;
struct APerformanceHintSession;
struct AWorkDuration;
struct AThermalManager;
struct AChoreographer;
struct AChoreographerFrameCallbackData;

using VsyncDispatchFn = void (*)(std::int64_t frame_time_ns, std::int64_t deadline_ns, void* user_data);

/// Dynamically loads Android 10–17 NDK performance, thermal, Choreographer, and
/// Adaptive Refresh Rate (ARR) APIs via explicit `dlopen("libnativewindow.so")` /
/// `dlopen("libandroid.so")` with `RTLD_DEFAULT` fallback so `minSdk = 28` never
/// triggers UnsatisfiedLinkError and Android 17 linker namespaces resolve ARR symbols.
class AdpfArrManager {
public:
    AdpfArrManager() noexcept;
    ~AdpfArrManager() noexcept;

    AdpfArrManager(const AdpfArrManager&) = delete;
    AdpfArrManager& operator=(const AdpfArrManager&) = delete;

    /// Initializes ADPF session for the calling render thread's TID.
    void init_for_render_thread(std::int32_t render_tid, std::int64_t target_frame_ns) noexcept;

    /// Shuts down ADPF session, thermal manager, and dynamically loaded handles cleanly.
    void shutdown() noexcept;

    /// Clears the deduplicated frame-rate cache when a surface detaches or changes.
    void reset_frame_rate_cache() noexcept;

    /// Requests a display frame-rate hint via ARR APIs (120 Hz active, 60 Hz thermal, 0 Hz idle).
    void apply_frame_rate_hint(ANativeWindow* window, float hz, bool active_animation) noexcept;

    /// Reports measured CPU + GPU frame duration to ADPF (uses AWorkDuration on API 35+ when present).
    void report_frame_duration(
        std::int64_t start_ns,
        std::int64_t cpu_ns,
        std::int64_t gpu_ns,
        std::int64_t total_ns
    ) noexcept;

    /// Polls thermal headroom (throttled to <= 1 Hz). Returns 0.0..1.5+, or -1.0 if unsupported.
    float poll_thermal_headroom(std::int64_t now_ns) noexcept;

    /// Returns true if thermal throttling should kick in (headroom > 0.85 or severe status).
    [[nodiscard]] bool is_thermally_throttled() const noexcept { return thermally_throttled_; }

    /// Returns current target refresh rate (Hz) considering thermal headroom.
    [[nodiscard]] float current_target_hz() const noexcept { return current_target_hz_; }

    /// Schedules one vsync callback on the calling thread's ALooper (event-driven; no spin).
    void request_vsync(VsyncDispatchFn fn, void* user_data) noexcept;

    [[nodiscard]] bool has_adpf() const noexcept { return hint_session_ != nullptr; }
    [[nodiscard]] bool has_arr() const noexcept {
        return fn_set_frame_rate_strategy_ != nullptr || fn_set_frame_rate_ != nullptr;
    }
    [[nodiscard]] bool has_arr_strategy() const noexcept { return fn_set_frame_rate_strategy_ != nullptr; }
    [[nodiscard]] bool has_arr_simple() const noexcept { return fn_set_frame_rate_ != nullptr; }
    [[nodiscard]] bool has_work_duration() const noexcept { return fn_report_work_duration2_ != nullptr; }
    [[nodiscard]] bool has_thermal() const noexcept { return thermal_manager_ != nullptr; }
    [[nodiscard]] bool is_vsync_pending() const noexcept { return vsync_pending_; }

    // Internal trampoline entry points used by static C callbacks.
    void dispatch_vsync(std::int64_t frame_time_ns, std::int64_t deadline_ns) noexcept;

private:
    using FnHintGetManager = APerformanceHintManager* (*)();
    using FnHintCreateSession = APerformanceHintSession* (*)(APerformanceHintManager*, const std::int32_t*, std::size_t, std::int64_t);
    using FnHintReportActual = int (*)(APerformanceHintSession*, std::int64_t);
    using FnHintReportActual2 = int (*)(APerformanceHintSession*, AWorkDuration*);
    using FnHintUpdateTarget = int (*)(APerformanceHintSession*, std::int64_t);
    using FnHintCloseSession = void (*)(APerformanceHintSession*);

    using FnWorkDurationCreate = AWorkDuration* (*)();
    using FnWorkDurationRelease = void (*)(AWorkDuration*);
    using FnWorkDurationSetI64 = void (*)(AWorkDuration*, std::int64_t);

    using FnThermalAcquire = AThermalManager* (*)();
    using FnThermalRelease = void (*)(AThermalManager*);
    using FnThermalHeadroom = float (*)(AThermalManager*, int32_t);
    using FnThermalStatus = int32_t (*)(AThermalManager*);

    using ChoreographerFrameCb64 = void (*)(std::int64_t, void*);
    using ChoreographerVsyncCb = void (*)(const AChoreographerFrameCallbackData*, void*);
    using FnChoreoGetInstance = AChoreographer* (*)();
    using FnChoreoPost64 = void (*)(AChoreographer*, ChoreographerFrameCb64, void*);
    using FnChoreoPostVsync = void (*)(AChoreographer*, ChoreographerVsyncCb, void*);
    using FnChoreoGetFrameTime = std::int64_t (*)(const AChoreographerFrameCallbackData*);
    using FnChoreoGetTimelinesLen = std::size_t (*)(const AChoreographerFrameCallbackData*);
    using FnChoreoGetDeadline = std::int64_t (*)(const AChoreographerFrameCallbackData*, std::size_t);

    using FnSetFrameRate = int32_t (*)(ANativeWindow*, float, int8_t);
    using FnSetFrameRateStrategy = int32_t (*)(ANativeWindow*, float, int8_t, int8_t);

    void resolve_symbols() noexcept;
    void close_libraries() noexcept;

    void* lib_nativewindow_ = nullptr;
    void* lib_android_ = nullptr;
    bool symbols_resolved_ = false;

    FnHintGetManager fn_hint_get_manager_ = nullptr;
    FnHintCreateSession fn_hint_create_session_ = nullptr;
    FnHintReportActual fn_hint_report_actual_ = nullptr;
    FnHintReportActual2 fn_report_work_duration2_ = nullptr;
    FnHintUpdateTarget fn_hint_update_target_ = nullptr;
    FnHintCloseSession fn_hint_close_session_ = nullptr;

    FnWorkDurationCreate fn_wd_create_ = nullptr;
    FnWorkDurationRelease fn_wd_release_ = nullptr;
    FnWorkDurationSetI64 fn_wd_set_start_ = nullptr;
    FnWorkDurationSetI64 fn_wd_set_total_ = nullptr;
    FnWorkDurationSetI64 fn_wd_set_cpu_ = nullptr;
    FnWorkDurationSetI64 fn_wd_set_gpu_ = nullptr;

    FnThermalAcquire fn_thermal_acquire_ = nullptr;
    FnThermalRelease fn_thermal_release_ = nullptr;
    FnThermalHeadroom fn_thermal_headroom_ = nullptr;
    FnThermalStatus fn_thermal_status_ = nullptr;

    FnChoreoGetInstance fn_choreo_get_ = nullptr;
    FnChoreoPost64 fn_choreo_post64_ = nullptr;
    FnChoreoPostVsync fn_choreo_post_vsync_ = nullptr;
    FnChoreoGetFrameTime fn_choreo_frame_time_ = nullptr;
    FnChoreoGetTimelinesLen fn_choreo_timelines_len_ = nullptr;
    FnChoreoGetDeadline fn_choreo_deadline_ = nullptr;

    FnSetFrameRate fn_set_frame_rate_ = nullptr;
    FnSetFrameRateStrategy fn_set_frame_rate_strategy_ = nullptr;

    APerformanceHintSession* hint_session_ = nullptr;
    AWorkDuration* work_duration_ = nullptr;
    AThermalManager* thermal_manager_ = nullptr;
    AChoreographer* choreographer_ = nullptr;

    std::int64_t last_thermal_poll_ns_ = 0;
    float last_headroom_ = -1.0f;
    float current_target_hz_ = 0.0f;

    ANativeWindow* last_window_ = nullptr;
    float last_applied_hz_ = -1.0f;
    bool last_active_anim_ = false;

    bool thermally_throttled_ = false;
    bool vsync_pending_ = false;

    VsyncDispatchFn vsync_cb_ = nullptr;
    void* vsync_user_data_ = nullptr;
};

} // namespace ptbf::pacing

#endif // PTBUGFINDER_ADPF_ARR_MANAGER_HPP
