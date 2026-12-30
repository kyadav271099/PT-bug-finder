#include "adpf_arr_manager.hpp"

#include <android/log.h>
#include <dlfcn.h>

namespace ptbf::pacing {

namespace {
constexpr const char* kTag = "PTBF_ADPF";

// Android NDK ANativeWindow frame rate compatibility / change strategy enum constants.
constexpr std::int8_t kFrameRateCompatDefault = 0;
constexpr std::int8_t kFrameRateCompatFixedSource = 1;
constexpr std::int8_t kChangeFrameRateOnlyIfSeamless = 0;
constexpr std::int8_t kChangeFrameRateAlways = 1;

// Android AThermalStatus thresholds.
constexpr std::int32_t kThermalStatusSevere = 3;

template <typename Fn>
Fn load_sym_from(void* handle, const char* name) noexcept {
    if (handle == nullptr) {
        return nullptr;
    }
    return reinterpret_cast<Fn>(::dlsym(handle, name));
}

template <typename Fn>
Fn load_sym_chain(void* primary, void* secondary, const char* name) noexcept {
    if (Fn fn = load_sym_from<Fn>(primary, name); fn != nullptr) {
        return fn;
    }
    if (Fn fn = load_sym_from<Fn>(secondary, name); fn != nullptr) {
        return fn;
    }
    return reinterpret_cast<Fn>(::dlsym(RTLD_DEFAULT, name));
}

void choreo_vsync_trampoline(const AChoreographerFrameCallbackData* data, void* user_data) {
    auto* self = static_cast<AdpfArrManager*>(user_data);
    if (self == nullptr) {
        return;
    }
    self->dispatch_vsync(0, 0);
    (void)data;
}

void choreo_frame64_trampoline(std::int64_t frame_time_ns, void* user_data) {
    auto* self = static_cast<AdpfArrManager*>(user_data);
    if (self == nullptr) {
        return;
    }
    self->dispatch_vsync(frame_time_ns, frame_time_ns + 8'333'333LL);
}
} // namespace

AdpfArrManager::AdpfArrManager() noexcept {
    resolve_symbols();
    if (fn_thermal_acquire_ != nullptr) {
        thermal_manager_ = fn_thermal_acquire_();
    }
}

AdpfArrManager::~AdpfArrManager() noexcept {
    shutdown();
}

void AdpfArrManager::resolve_symbols() noexcept {
    if (symbols_resolved_) {
        return;
    }
    // Explicitly open libnativewindow.so first: on Android 17 linker namespaces,
    // ANativeWindow_setFrameRateWithChangeStrategy is NOT guaranteed visible in RTLD_DEFAULT.
    if (lib_nativewindow_ == nullptr) {
        lib_nativewindow_ = ::dlopen("libnativewindow.so", RTLD_NOW | RTLD_LOCAL);
    }
    if (lib_android_ == nullptr) {
        lib_android_ = ::dlopen("libandroid.so", RTLD_NOW | RTLD_LOCAL);
    }

    fn_hint_get_manager_ = load_sym_chain<FnHintGetManager>(lib_android_, lib_nativewindow_, "APerformanceHint_getManager");
    fn_hint_create_session_ = load_sym_chain<FnHintCreateSession>(lib_android_, lib_nativewindow_, "APerformanceHint_createSession");
    fn_hint_report_actual_ = load_sym_chain<FnHintReportActual>(lib_android_, lib_nativewindow_, "APerformanceHint_reportActualWorkDuration");
    fn_report_work_duration2_ = load_sym_chain<FnHintReportActual2>(lib_android_, lib_nativewindow_, "APerformanceHint_reportActualWorkDuration2");
    fn_hint_update_target_ = load_sym_chain<FnHintUpdateTarget>(lib_android_, lib_nativewindow_, "APerformanceHint_updateTargetWorkDuration");
    fn_hint_close_session_ = load_sym_chain<FnHintCloseSession>(lib_android_, lib_nativewindow_, "APerformanceHint_closeSession");

    fn_wd_create_ = load_sym_chain<FnWorkDurationCreate>(lib_android_, lib_nativewindow_, "AWorkDuration_create");
    fn_wd_release_ = load_sym_chain<FnWorkDurationRelease>(lib_android_, lib_nativewindow_, "AWorkDuration_release");
    fn_wd_set_start_ = load_sym_chain<FnWorkDurationSetI64>(lib_android_, lib_nativewindow_, "AWorkDuration_setWorkPeriodStartTimestampNanos");
    fn_wd_set_total_ = load_sym_chain<FnWorkDurationSetI64>(lib_android_, lib_nativewindow_, "AWorkDuration_setActualTotalDurationNanos");
    fn_wd_set_cpu_ = load_sym_chain<FnWorkDurationSetI64>(lib_android_, lib_nativewindow_, "AWorkDuration_setActualCpuDurationNanos");
    fn_wd_set_gpu_ = load_sym_chain<FnWorkDurationSetI64>(lib_android_, lib_nativewindow_, "AWorkDuration_setActualGpuDurationNanos");

    fn_thermal_acquire_ = load_sym_chain<FnThermalAcquire>(lib_android_, lib_nativewindow_, "AThermal_acquireManager");
    fn_thermal_release_ = load_sym_chain<FnThermalRelease>(lib_android_, lib_nativewindow_, "AThermal_releaseManager");
    fn_thermal_headroom_ = load_sym_chain<FnThermalHeadroom>(lib_android_, lib_nativewindow_, "AThermal_getThermalHeadroom");
    fn_thermal_status_ = load_sym_chain<FnThermalStatus>(lib_android_, lib_nativewindow_, "AThermal_getCurrentThermalStatus");

    fn_choreo_get_ = load_sym_chain<FnChoreoGetInstance>(lib_android_, lib_nativewindow_, "AChoreographer_getInstance");
    fn_choreo_post64_ = load_sym_chain<FnChoreoPost64>(lib_android_, lib_nativewindow_, "AChoreographer_postFrameCallback64");
    fn_choreo_post_vsync_ = load_sym_chain<FnChoreoPostVsync>(lib_android_, lib_nativewindow_, "AChoreographer_postVsyncCallback");
    fn_choreo_frame_time_ = load_sym_chain<FnChoreoGetFrameTime>(lib_android_, lib_nativewindow_, "AChoreographerFrameCallbackData_getFrameTimeNanos");
    fn_choreo_timelines_len_ = load_sym_chain<FnChoreoGetTimelinesLen>(lib_android_, lib_nativewindow_, "AChoreographerFrameCallbackData_getFrameTimelinesLength");
    fn_choreo_deadline_ = load_sym_chain<FnChoreoGetDeadline>(lib_android_, lib_nativewindow_, "AChoreographerFrameCallbackData_getFrameTimelineDeadlineNanos");

    // ARR symbols live in libnativewindow.so (API 30/31+).
    fn_set_frame_rate_strategy_ = load_sym_chain<FnSetFrameRateStrategy>(
        lib_nativewindow_, lib_android_, "ANativeWindow_setFrameRateWithChangeStrategy"
    );
    fn_set_frame_rate_ = load_sym_chain<FnSetFrameRate>(
        lib_nativewindow_, lib_android_, "ANativeWindow_setFrameRate"
    );

    symbols_resolved_ = true;
}

void AdpfArrManager::close_libraries() noexcept {
    fn_hint_get_manager_ = nullptr;
    fn_hint_create_session_ = nullptr;
    fn_hint_report_actual_ = nullptr;
    fn_report_work_duration2_ = nullptr;
    fn_hint_update_target_ = nullptr;
    fn_hint_close_session_ = nullptr;

    fn_wd_create_ = nullptr;
    fn_wd_release_ = nullptr;
    fn_wd_set_start_ = nullptr;
    fn_wd_set_total_ = nullptr;
    fn_wd_set_cpu_ = nullptr;
    fn_wd_set_gpu_ = nullptr;

    fn_thermal_acquire_ = nullptr;
    fn_thermal_release_ = nullptr;
    fn_thermal_headroom_ = nullptr;
    fn_thermal_status_ = nullptr;

    fn_choreo_get_ = nullptr;
    fn_choreo_post64_ = nullptr;
    fn_choreo_post_vsync_ = nullptr;
    fn_choreo_frame_time_ = nullptr;
    fn_choreo_timelines_len_ = nullptr;
    fn_choreo_deadline_ = nullptr;

    fn_set_frame_rate_strategy_ = nullptr;
    fn_set_frame_rate_ = nullptr;

    if (lib_nativewindow_ != nullptr) {
        ::dlclose(lib_nativewindow_);
        lib_nativewindow_ = nullptr;
    }
    if (lib_android_ != nullptr) {
        ::dlclose(lib_android_);
        lib_android_ = nullptr;
    }
    symbols_resolved_ = false;
}

void AdpfArrManager::init_for_render_thread(std::int32_t render_tid, std::int64_t target_frame_ns) noexcept {
    if (!symbols_resolved_) {
        resolve_symbols();
    }
    if (thermal_manager_ == nullptr && fn_thermal_acquire_ != nullptr) {
        thermal_manager_ = fn_thermal_acquire_();
    }
    if (fn_choreo_get_ != nullptr) {
        choreographer_ = fn_choreo_get_();
    }
    if (hint_session_ == nullptr && fn_hint_get_manager_ != nullptr && fn_hint_create_session_ != nullptr) {
        APerformanceHintManager* mgr = fn_hint_get_manager_();
        if (mgr != nullptr) {
            const std::int32_t tids[1] = { render_tid };
            hint_session_ = fn_hint_create_session_(mgr, tids, 1, target_frame_ns);
            if (hint_session_ != nullptr && fn_wd_create_ != nullptr && fn_report_work_duration2_ != nullptr) {
                work_duration_ = fn_wd_create_();
            }
        }
    }
    __android_log_print(
        ANDROID_LOG_INFO, kTag,
        "ADPF session=%p workDuration2=%d thermal=%p arr=%d (strategy=%d simple=%d)",
        static_cast<void*>(hint_session_),
        work_duration_ != nullptr ? 1 : 0,
        static_cast<void*>(thermal_manager_),
        has_arr() ? 1 : 0,
        has_arr_strategy() ? 1 : 0,
        has_arr_simple() ? 1 : 0
    );
}

void AdpfArrManager::shutdown() noexcept {
    vsync_pending_ = false;
    vsync_cb_ = nullptr;
    vsync_user_data_ = nullptr;
    choreographer_ = nullptr;
    reset_frame_rate_cache();

    if (work_duration_ != nullptr && fn_wd_release_ != nullptr) {
        fn_wd_release_(work_duration_);
        work_duration_ = nullptr;
    }
    if (hint_session_ != nullptr && fn_hint_close_session_ != nullptr) {
        fn_hint_close_session_(hint_session_);
        hint_session_ = nullptr;
    }
    if (thermal_manager_ != nullptr && fn_thermal_release_ != nullptr) {
        fn_thermal_release_(thermal_manager_);
        thermal_manager_ = nullptr;
    }
    close_libraries();
}

void AdpfArrManager::reset_frame_rate_cache() noexcept {
    last_window_ = nullptr;
    last_applied_hz_ = -1.0f;
    last_active_anim_ = false;
}

void AdpfArrManager::apply_frame_rate_hint(ANativeWindow* window, float hz, bool active_animation) noexcept {
    if (window == nullptr) {
        return;
    }
    float effective_hz = hz;
    if (active_animation && thermally_throttled_ && effective_hz > 60.0f) {
        effective_hz = 60.0f;
    }
    current_target_hz_ = effective_hz;

    // Deduplicate strictly by (window, effective_hz, active_animation) so re-attached
    // surfaces always receive their initial frame-rate hint without spamming SurfaceFlinger.
    if (window == last_window_ &&
        effective_hz == last_applied_hz_ &&
        active_animation == last_active_anim_) {
        return;
    }
    last_window_ = window;
    last_applied_hz_ = effective_hz;
    last_active_anim_ = active_animation;

    const std::int8_t compat = (effective_hz > 0.0f) ? kFrameRateCompatFixedSource : kFrameRateCompatDefault;
    const std::int8_t strategy = active_animation ? kChangeFrameRateAlways : kChangeFrameRateOnlyIfSeamless;

    if (fn_set_frame_rate_strategy_ != nullptr) {
        (void)fn_set_frame_rate_strategy_(window, effective_hz, compat, strategy);
    } else if (fn_set_frame_rate_ != nullptr) {
        (void)fn_set_frame_rate_(window, effective_hz, compat);
    }

    if (hint_session_ != nullptr && fn_hint_update_target_ != nullptr && effective_hz > 0.0f) {
        const auto target_ns = static_cast<std::int64_t>(1'000'000'000.0 / static_cast<double>(effective_hz));
        (void)fn_hint_update_target_(hint_session_, target_ns);
    }
}

void AdpfArrManager::report_frame_duration(
    std::int64_t start_ns,
    std::int64_t cpu_ns,
    std::int64_t gpu_ns,
    std::int64_t total_ns
) noexcept {
    if (hint_session_ == nullptr || total_ns <= 0) {
        return;
    }
    if (work_duration_ != nullptr && fn_report_work_duration2_ != nullptr &&
        fn_wd_set_start_ != nullptr && fn_wd_set_total_ != nullptr &&
        fn_wd_set_cpu_ != nullptr && fn_wd_set_gpu_ != nullptr) {
        fn_wd_set_start_(work_duration_, start_ns);
        fn_wd_set_total_(work_duration_, total_ns);
        fn_wd_set_cpu_(work_duration_, cpu_ns > 0 ? cpu_ns : total_ns);
        fn_wd_set_gpu_(work_duration_, gpu_ns > 0 ? gpu_ns : 0);
        (void)fn_report_work_duration2_(hint_session_, work_duration_);
    } else if (fn_hint_report_actual_ != nullptr) {
        (void)fn_hint_report_actual_(hint_session_, total_ns);
    }
}

float AdpfArrManager::poll_thermal_headroom(std::int64_t now_ns) noexcept {
    if (thermal_manager_ == nullptr) {
        return -1.0f;
    }
    // Rate-limit thermal queries to once per second to stay well inside Android API budgets.
    if (last_thermal_poll_ns_ != 0 && (now_ns - last_thermal_poll_ns_) < 1'000'000'000LL) {
        return last_headroom_;
    }
    last_thermal_poll_ns_ = now_ns;

    bool throttle = false;
    if (fn_thermal_headroom_ != nullptr) {
        const float hr = fn_thermal_headroom_(thermal_manager_, 1);
        if (hr >= 0.0f) {
            last_headroom_ = hr;
            if (hr > 0.85f) {
                throttle = true;
            }
        }
    }
    if (!throttle && fn_thermal_status_ != nullptr) {
        const std::int32_t status = fn_thermal_status_(thermal_manager_);
        if (status >= kThermalStatusSevere) {
            throttle = true;
        }
    }
    thermally_throttled_ = throttle;
    return last_headroom_;
}

void AdpfArrManager::request_vsync(VsyncDispatchFn fn, void* user_data) noexcept {
    if (vsync_pending_ || fn == nullptr) {
        return;
    }
    vsync_cb_ = fn;
    vsync_user_data_ = user_data;
    if (choreographer_ == nullptr && fn_choreo_get_ != nullptr) {
        choreographer_ = fn_choreo_get_();
    }
    if (choreographer_ == nullptr) {
        return;
    }
    vsync_pending_ = true;
    if (fn_choreo_post_vsync_ != nullptr) {
        fn_choreo_post_vsync_(choreographer_, &choreo_vsync_trampoline, this);
    } else if (fn_choreo_post64_ != nullptr) {
        fn_choreo_post64_(choreographer_, &choreo_frame64_trampoline, this);
    } else {
        vsync_pending_ = false;
    }
}

void AdpfArrManager::dispatch_vsync(std::int64_t frame_time_ns, std::int64_t deadline_ns) noexcept {
    vsync_pending_ = false;
    VsyncDispatchFn cb = vsync_cb_;
    void* ud = vsync_user_data_;
    vsync_cb_ = nullptr;
    vsync_user_data_ = nullptr;
    if (cb != nullptr) {
        cb(frame_time_ns, deadline_ns, ud);
    }
}

} // namespace ptbf::pacing
