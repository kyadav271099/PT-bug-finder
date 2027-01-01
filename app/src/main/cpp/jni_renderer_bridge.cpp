#include "adpf_arr_manager.hpp"
#include "font_atlas.hpp"
#include "posix_mem.hpp"
#include "timeline_controller.hpp"
#include "vk_context.hpp"
#include "vk_renderer.hpp"

#include "line.frag.spv.hpp"
#include "line.vert.spv.hpp"
#include "slice.frag.spv.hpp"
#include "slice.vert.spv.hpp"
#include "text.frag.spv.hpp"
#include "text.vert.spv.hpp"

#include <android/log.h>
#include <android/looper.h>
#include <android/native_window_jni.h>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <jni.h>
#include <memory>
#include <mutex>
#include <pthread.h>
#include <string>
#include <sys/eventfd.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <thread>
#include <unistd.h>
#include <vector>

namespace {

constexpr const char* kTag = "PTBF_JNI_VK";
constexpr const char* kRendTag = "PTBF_VKREND";
constexpr std::uint32_t kHeaderFlagFlamegraphOnly = 1u;
constexpr std::int64_t kResizeChurnIgnorePx = 2;
constexpr std::uint32_t kMaxConsecutiveAcquireTimeouts = 3u;
constexpr std::int64_t kVsyncWatchdogNs = 34'000'000LL;

inline bool is_flamegraph_packet(const ptbf::proto::ViewportHeader& hdr) noexcept {
    return ((hdr.flags & kHeaderFlagFlamegraphOnly) != 0u) ||
           (hdr.track_count == 0u &&
            hdr.slice_count == 0u &&
            hdr.sched_count == 0u &&
            hdr.jank_count == 0u &&
            hdr.flame_count > 0u);
}

std::int64_t now_monotonic_ns() noexcept {
    const auto now = std::chrono::steady_clock::now().time_since_epoch();
    return std::chrono::duration_cast<std::chrono::nanoseconds>(now).count();
}

std::int32_t current_tid() noexcept {
    return static_cast<std::int32_t>(::syscall(SYS_gettid));
}

std::string jstring_to_utf8(JNIEnv* env, jstring s) {
    if (env == nullptr || s == nullptr) {
        return {};
    }
    const char* chars = env->GetStringUTFChars(s, nullptr);
    if (chars == nullptr) {
        return {};
    }
    std::string out(chars);
    env->ReleaseStringUTFChars(s, chars);
    return out;
}

jlong float_to_jlong_bits(float v) noexcept {
    std::uint32_t bits = 0u;
    std::memcpy(&bits, &v, sizeof(bits));
    return static_cast<jlong>(bits);
}

/// Deterministic single-thread Vulkan engine hosting VkContext, VkRenderer, TimelineController,
/// and AdpfArrManager. Uses event-driven AChoreographer + ALooper (0 FPS idle).
/// Device, pipelines, descriptor sets, double-buffered SSBOs, font atlas, and viewport data
/// remain alive across surface detach/attach and mode-switch cycles (tab switches / SAF picker returns).
class RendererEngine {
public:
    RendererEngine() : atlas_(ptbf::font::build_sdf_atlas()) {
        wake_fd_ = ::eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    }
    ~RendererEngine() noexcept {
        shutdown();
        if (wake_fd_ >= 0) {
            ::close(wake_fd_);
            wake_fd_ = -1;
        }
    }

    void init(const std::string& cache_dir, float density) {
        std::lock_guard<std::mutex> lock(state_mu_);
        cache_dir_ = cache_dir;
        density_ = (density >= 1.0f && density <= 6.0f) ? density : 2.75f;
        if (!thread_running_.load(std::memory_order_acquire)) {
            stop_requested_.store(false, std::memory_order_release);
            thread_running_.store(true, std::memory_order_release);
            render_thread_ = std::thread([this]() {
                ::prctl(PR_SET_NAME, "ptbf-vk-render", 0, 0, 0);
                (void)::pthread_setname_np(::pthread_self(), "ptbf-vk-render");
                renderThreadMain();
            });
        }
        wake_render_thread(true);
    }

    void attach_surface(ANativeWindow* window, std::uint32_t width, std::uint32_t height) {
        if (window == nullptr) return;
        ANativeWindow_acquire(window);
        std::lock_guard<std::mutex> lock(state_mu_);
        if (pending_window_ != nullptr) {
            ANativeWindow_release(pending_window_);
        }
        pending_window_ = window;
        pending_width_ = width;
        pending_height_ = height;
        detach_requested_.store(false, std::memory_order_release);
        render_paused_.store(caller_paused_.load(std::memory_order_acquire), std::memory_order_release);
        surface_op_ = SurfaceOp::Attach;
        // Release any superseded detach waiter cleanly before proceeding with the new surface.
        if (detach_ack_done_ < detach_ack_target_) {
            detach_ack_done_ = detach_ack_target_;
            detach_cv_.notify_all();
        }
        consecutive_acquire_timeouts_ = 0u;
        consecutive_suboptimal_recreates_ = 0u;
        controller_.set_viewport_size(static_cast<float>(width), static_cast<float>(height), density_);
        wake_render_thread(true);
    }

    void surface_changed(std::uint32_t width, std::uint32_t height, float density) {
        std::lock_guard<std::mutex> lock(state_mu_);
        const float clamped_density = (density >= 1.0f && density <= 6.0f) ? density : density_;
        const bool density_same = (std::fabs(clamped_density - density_) < 0.001f);
        const bool swapchain_healthy = vk_ctx_.has_swapchain() && !vk_ctx_.is_swapchain_suboptimal();

        // Ignore degenerate 0/1px transient sizes emitted during IME animation or sheet transitions.
        if ((width <= 1u || height <= 1u) && swapchain_healthy) {
            return;
        }

        const bool size_same = (width == pending_width_ && height == pending_height_);
        const std::int64_t dw = std::llabs(static_cast<std::int64_t>(width) - static_cast<std::int64_t>(pending_width_));
        const std::int64_t dh = std::llabs(static_cast<std::int64_t>(height) - static_cast<std::int64_t>(pending_height_));
        const bool tiny_churn = (pending_width_ > 1u && pending_height_ > 1u && dw <= kResizeChurnIgnorePx && dh <= kResizeChurnIgnorePx);

        if ((size_same || tiny_churn) && density_same && swapchain_healthy) {
            return;
        }

        pending_width_ = width;
        pending_height_ = height;
        density_ = clamped_density;
        if (surface_op_ == SurfaceOp::None) {
            surface_op_ = SurfaceOp::Resize;
        }
        consecutive_acquire_timeouts_ = 0u;
        consecutive_suboptimal_recreates_ = 0u;
        // Horizontal [viewStartNs, viewEndNs] stays strictly invariant on surface resize.
        controller_.set_viewport_size(static_cast<float>(width), static_cast<float>(height), density_);
        wake_render_thread(true);
    }

    void detach_surface() {
        const std::int64_t detach_start_ns = now_monotonic_ns();
        // Immediately halt vsync scheduling, pause rendering, and abort any in-flight acquire/present
        // BEFORE waking ptbf-vk-render so Surface detached completes in < 3 ms 100% of the time.
        surface_attached_.store(false, std::memory_order_release);
        render_paused_.store(true, std::memory_order_release);
        detach_requested_.store(true, std::memory_order_release);
        vsync_pending_.store(false, std::memory_order_release);
        vsync_fired_.store(false, std::memory_order_release);
        vsync_post_time_ns_.store(0, std::memory_order_release);
        std::unique_lock<std::mutex> lock(state_mu_);
        if (pending_window_ != nullptr) {
            ANativeWindow_release(pending_window_);
            pending_window_ = nullptr;
        }
        surface_op_ = SurfaceOp::Detach;
        const std::uint64_t target_seq = ++detach_ack_target_;
        // Wake render thread immediately via BOTH non-blocking eventfd AND ALooper_wake.
        wake_render_thread(true);
        bool timed_out = false;
        if (thread_running_.load(std::memory_order_acquire)) {
            const bool acked = detach_cv_.wait_for(
                lock,
                std::chrono::milliseconds(250),
                [this, target_seq]() {
                    return detach_ack_done_ >= target_seq ||
                           !thread_running_.load(std::memory_order_acquire);
                }
            );
            timed_out = !acked;
        }
        const double elapsed_ms = static_cast<double>(now_monotonic_ns() - detach_start_ns) * 1e-6;
        __android_log_print(
            timed_out ? ANDROID_LOG_WARN : ANDROID_LOG_INFO,
            kRendTag,
            "Surface detached in %.2f ms%s",
            elapsed_ms,
            timed_out ? " (safety timeout)" : ""
        );
    }

    void shutdown() {
        surface_attached_.store(false, std::memory_order_release);
        render_paused_.store(true, std::memory_order_release);
        detach_requested_.store(true, std::memory_order_release);
        vsync_pending_.store(false, std::memory_order_release);
        vsync_fired_.store(false, std::memory_order_release);
        vsync_post_time_ns_.store(0, std::memory_order_release);
        {
            std::lock_guard<std::mutex> lock(state_mu_);
            stop_requested_.store(true, std::memory_order_release);
            if (pending_window_ != nullptr) {
                ANativeWindow_release(pending_window_);
                pending_window_ = nullptr;
            }
            wake_render_thread(true);
        }
        if (render_thread_.joinable()) {
            render_thread_.join();
        }
        thread_running_.store(false, std::memory_order_release);
        detach_cv_.notify_all();
    }

    bool upload_viewport(const void* data, std::size_t len) {
        std::shared_ptr<ptbf::vk::VkRenderer> local_renderer;
        {
            std::unique_lock<std::mutex> lock(renderer_ptr_mu_, std::try_to_lock);
            if (lock.owns_lock()) {
                local_renderer = renderer_;
            }
        }

        bool ok = false;
        if (local_renderer != nullptr) {
            ok = local_renderer->submit_viewport_buffer(data, len, controller_);
        } else {
            ok = submit_viewport_fallback(data, len);
        }

        if (ok && (local_renderer == nullptr || local_renderer->has_pending_viewport_buffer())) {
            wake_fast();
        }
        return ok;
    }

    void set_view_mode(std::int32_t mode) {
        const bool changed = (controller_.view_mode() != mode);
        controller_.set_view_mode(mode);
        if (changed) {
            std::lock_guard<std::mutex> lock(state_mu_);
            pending_mode_switch_.store(mode, std::memory_order_release);
            consecutive_acquire_timeouts_ = 0u;
            wake_render_thread(true);
        }
    }

    void set_render_paused(bool paused) noexcept {
        caller_paused_.store(paused, std::memory_order_release);
        render_paused_.store(paused, std::memory_order_release);
        if (!paused) {
            paused_present_count_.store(0u, std::memory_order_release);
            paused_present_warned_.store(false, std::memory_order_release);
            resume_needs_redraw_.store(true, std::memory_order_release);
        }
        // Always wake non-blockingly so pausing immediately drops ARR rate to 0.0f.
        wake_fast();
    }

    /// Wakes the render thread immediately using BOTH non-blocking `eventfd` AND `ALooper_wake`.
    /// When `guaranteed_looper_wake` is false (touch hot path), uses `try_to_lock` on `looper_mu_`
    /// so Android's main thread stays 100% wait-free while still waking in < 0.05 ms.
    void wake_render_thread(bool guaranteed_looper_wake) noexcept {
        if (wake_fd_ >= 0) {
            const std::uint64_t one = 1u;
            (void)::write(wake_fd_, &one, sizeof(one));
        }
        if (guaranteed_looper_wake) {
            std::lock_guard<std::mutex> llock(looper_mu_);
            if (ALooper* looper = render_looper_.load(std::memory_order_acquire)) {
                ALooper_wake(looper);
            }
        } else {
            std::unique_lock<std::mutex> llock(looper_mu_, std::try_to_lock);
            if (llock.owns_lock()) {
                if (ALooper* looper = render_looper_.load(std::memory_order_acquire)) {
                    ALooper_wake(looper);
                }
            }
        }
    }

    void wake_fast() noexcept {
        wake_render_thread(false);
    }

    void request_render() {
        std::lock_guard<std::mutex> lock(state_mu_);
        consecutive_acquire_timeouts_ = 0u;
        controller_.bump_scene_generation();
        wake_render_thread(true);
    }

    void wake_if_scene_changed(std::uint64_t gen_before) {
        if (controller_.scene_generation() != gen_before || controller_.has_active_animation()) {
            std::lock_guard<std::mutex> lock(state_mu_);
            consecutive_acquire_timeouts_ = 0u;
            wake_render_thread(true);
        }
    }

    void trim_memory(int level) {
        // TRIM_MEMORY_UI_HIDDEN (20) fires on every SAF picker open / tab switch:
        // NEVER destroy pipelines, SSBOs, font atlas, or retained viewport data at level <= 20.
        if (level < 40) {
            return;
        }
        controller_.trim_memory(level);
        {
            std::unique_lock<std::mutex> lock(fallback_upload_mutex_, std::try_to_lock);
            if (lock.owns_lock()) {
                std::uint32_t active = kNoFallbackSlot;
                std::uint32_t draining = kNoFallbackSlot;
                std::uint32_t pending = kNoFallbackSlot;
                {
                    std::lock_guard<std::mutex> slot_lock(fallback_slot_mutex_);
                    active = fallback_active_slot_;
                    draining = fallback_draining_slot_;
                    pending = fallback_pending_slot_;
                }
                for (std::uint32_t i = 0; i < kFallbackSlotCount; ++i) {
                    if (i == active || i == draining || i == pending) {
                        continue;
                    }
                    auto& buf = fallback_staging_[i];
                    if (buf.capacity() > ptbf::proto::kMaxViewportBufferBytes) {
                        std::vector<std::uint8_t>().swap(buf);
                    }
                }
            }
        }
        std::lock_guard<std::mutex> lock(state_mu_);
        trim_pending_level_ = level;
        wake_render_thread(true);
    }

    ptbf::timeline::TimelineController& controller() noexcept { return controller_; }

    ptbf::timeline::PerfStats stats() const noexcept {
        std::lock_guard<std::mutex> lock(stats_mu_);
        return stats_;
    }

private:
    enum class SurfaceOp { None, Attach, Resize, Detach };

    bool submit_viewport_fallback(const void* data, std::size_t byte_len) {
        std::unique_lock<std::mutex> lock(fallback_upload_mutex_, std::try_to_lock);
        if (!lock.owns_lock()) {
            return false;
        }

        auto log_reject = [data, byte_len](ptbf::proto::ParseStatus status, const char* detail) {
            std::uint32_t magic = 0u;
            std::uint32_t ver = 0u;
            std::uint32_t total = 0u;
            if (data != nullptr && byte_len >= sizeof(ptbf::proto::ViewportHeader)) {
                ptbf::proto::ViewportHeader hdr{};
                std::memcpy(&hdr, data, sizeof(hdr));
                magic = hdr.magic;
                ver = hdr.version;
                total = hdr.total_bytes;
            }
            __android_log_print(
                ANDROID_LOG_WARN, kRendTag,
                "Viewport upload rejected: reason=%s detail=%s byte_len=%zu magic=0x%08x ver=%u total=%u",
                ptbf::proto::parse_status_name(status),
                detail != nullptr ? detail : "unknown",
                byte_len,
                magic,
                ver,
                total
            );
        };

        ptbf::proto::ViewportView pre_view{};
        ptbf::proto::ParseStatus status = ptbf::proto::ParseStatus::Ok;
        const char* detail = "ok";
        if (!ptbf::proto::parse_viewport_buffer_ex(data, byte_len, pre_view, &status, &detail)) {
            log_reject(status, detail);
            return false;
        }

        std::uint32_t write_idx = kNoFallbackSlot;
        {
            std::lock_guard<std::mutex> slot_lock(fallback_slot_mutex_);
            for (std::uint32_t i = 0; i < kFallbackSlotCount; ++i) {
                if (i != fallback_active_slot_ && i != fallback_draining_slot_ && i != fallback_pending_slot_) {
                    write_idx = i;
                    break;
                }
            }
            if (write_idx == kNoFallbackSlot && fallback_pending_slot_ != kNoFallbackSlot &&
                fallback_pending_slot_ != fallback_active_slot_ &&
                fallback_pending_slot_ != fallback_draining_slot_) {
                write_idx = fallback_pending_slot_;
                fallback_pending_slot_ = kNoFallbackSlot;
                has_fallback_pending_.store(false, std::memory_order_release);
            }
        }
        if (write_idx == kNoFallbackSlot) {
            return false;
        }

        auto& stage = fallback_staging_[write_idx];
        stage.resize(pre_view.size);
        std::memcpy(stage.data(), data, pre_view.size);
        fallback_sizes_[write_idx] = pre_view.size;

        {
            std::lock_guard<std::mutex> slot_lock(fallback_slot_mutex_);
            fallback_pending_slot_ = write_idx;
            has_fallback_pending_.store(true, std::memory_order_release);
        }

        const auto now = std::chrono::steady_clock::now();
        const bool is_flame_buf = is_flamegraph_packet(pre_view.header);
        const bool mode_switched = fallback_has_logged_ && (is_flame_buf != fallback_last_logged_flame_mode_);
        const bool elapsed = fallback_has_logged_ &&
            ((now - fallback_last_log_time_) >= std::chrono::milliseconds(3000));
        if (!fallback_has_logged_ || mode_switched || elapsed) {
            fallback_has_logged_ = true;
            fallback_last_log_time_ = now;
            fallback_last_logged_flame_mode_ = is_flame_buf;
            __android_log_print(
                ANDROID_LOG_INFO, kRendTag,
                "Viewport staged (pre-surface): mode=%s tracks=%u totalTracks=%u slices=%u flames=%u bytes=%zu",
                is_flame_buf ? "flamegraph" : "timeline",
                pre_view.header.track_count,
                pre_view.header.total_track_count,
                pre_view.header.slice_count,
                pre_view.header.flame_count,
                pre_view.size
            );
        }
        return true;
    }

    bool drain_fallback_viewport() {
        if (!has_fallback_pending_.load(std::memory_order_acquire)) {
            return false;
        }
        std::uint32_t slot = kNoFallbackSlot;
        std::size_t byte_len = 0u;
        {
            std::lock_guard<std::mutex> slot_lock(fallback_slot_mutex_);
            if (fallback_pending_slot_ == kNoFallbackSlot) {
                has_fallback_pending_.store(false, std::memory_order_release);
                return false;
            }
            slot = fallback_pending_slot_;
            fallback_pending_slot_ = kNoFallbackSlot;
            fallback_draining_slot_ = slot;
            byte_len = fallback_sizes_[slot];
            has_fallback_pending_.store(false, std::memory_order_release);
        }
        ptbf::proto::ParseStatus status = ptbf::proto::ParseStatus::Ok;
        const char* detail = "ok";
        const bool ok = (byte_len > 0u && slot < kFallbackSlotCount &&
                         controller_.upload_viewport_buffer_checked(fallback_staging_[slot].data(), byte_len, &status, &detail));
        {
            std::lock_guard<std::mutex> slot_lock(fallback_slot_mutex_);
            if (ok) {
                fallback_active_slot_ = slot;
            }
            fallback_draining_slot_ = kNoFallbackSlot;
        }
        return ok;
    }

    static int on_wake_fd(int fd, int /*events*/, void* /*data*/) noexcept {
        std::uint64_t val = 0u;
        while (::read(fd, &val, sizeof(val)) == static_cast<ssize_t>(sizeof(val))) {
            // Drain all pending wake tokens.
        }
        return 1;
    }

    void drain_wake_fd() noexcept {
        if (wake_fd_ >= 0) {
            std::uint64_t val = 0u;
            while (::read(wake_fd_, &val, sizeof(val)) == static_cast<ssize_t>(sizeof(val))) {
            }
        }
    }

    void reset_vsync_pacing() noexcept {
        vsync_pending_.store(false, std::memory_order_release);
        vsync_fired_.store(false, std::memory_order_release);
        vsync_post_time_ns_.store(0, std::memory_order_release);
        last_vsync_frame_time_ns_.store(0, std::memory_order_release);
        last_presented_vsync_ns_.store(0, std::memory_order_release);
        last_present_start_ns_ = 0;
        last_present_done_ns_ = 0;
    }

    void schedule_vsync_if_needed() noexcept {
        if (render_paused_.load(std::memory_order_acquire) ||
            detach_requested_.load(std::memory_order_acquire) ||
            !surface_attached_.load(std::memory_order_acquire) ||
            !vk_ctx_.has_swapchain() ||
            renderer_ == nullptr) {
            return;
        }
        if (vsync_fired_.load(std::memory_order_acquire) ||
            vsync_pending_.load(std::memory_order_acquire)) {
            return;
        }
        vsync_pending_.store(true, std::memory_order_release);
        vsync_post_time_ns_.store(now_monotonic_ns(), std::memory_order_release);
        adpf_.request_vsync(&RendererEngine::vsync_callback, this);
        if (!adpf_.is_vsync_pending()) {
            // Choreographer unavailable fallback: allow one immediate frame instead of stalling.
            vsync_pending_.store(false, std::memory_order_release);
            vsync_post_time_ns_.store(0, std::memory_order_release);
            vsync_fired_.store(true, std::memory_order_release);
        }
    }

    static void vsync_callback(std::int64_t frame_time_ns, std::int64_t deadline_ns, void* user_data) {
        (void)deadline_ns;
        auto* self = static_cast<RendererEngine*>(user_data);
        if (self != nullptr) {
            self->vsync_pending_.store(false, std::memory_order_release);
            self->vsync_post_time_ns_.store(0, std::memory_order_release);
            if (self->render_paused_.load(std::memory_order_acquire) ||
                self->detach_requested_.load(std::memory_order_acquire) ||
                !self->surface_attached_.load(std::memory_order_acquire)) {
                return;
            }
            if (frame_time_ns > 0) {
                const std::int64_t prev_presented =
                    self->last_presented_vsync_ns_.load(std::memory_order_acquire);
                if (prev_presented > 0 && frame_time_ns <= prev_presented) {
                    // Never fire twice for the same vsync period.
                    return;
                }
                self->last_vsync_frame_time_ns_.store(frame_time_ns, std::memory_order_release);
            }
            self->vsync_fired_.store(true, std::memory_order_release);
        }
    }

    void process_surface_ops() {
        SurfaceOp op = SurfaceOp::None;
        ANativeWindow* new_win = nullptr;
        std::uint32_t w = 0, h = 0;
        std::uint64_t ack_seq = 0;
        bool detach_req = false;
        int trim_lvl = -1;
        std::string cache_dir;

        {
            std::lock_guard<std::mutex> lock(state_mu_);
            op = surface_op_;
            surface_op_ = SurfaceOp::None;
            detach_req = detach_requested_.exchange(false, std::memory_order_acq_rel);
            new_win = pending_window_;
            pending_window_ = nullptr;
            w = pending_width_;
            h = pending_height_;
            ack_seq = detach_ack_target_;
            trim_lvl = trim_pending_level_;
            trim_pending_level_ = -1;
            cache_dir = cache_dir_;
        }

        // Only shrink oversized SSBOs under genuine memory pressure (level >= 40).
        // Pipeline cache is saved strictly once on ptbf-vk-render right after initial pipeline creation.
        if (trim_lvl >= 40 && renderer_ != nullptr) {
            renderer_->trim_buffers();
        }

        if (op == SurfaceOp::Attach && new_win != nullptr) {
            const bool just_init_device = !vk_ctx_.is_device_ready();
            if (just_init_device) {
                vk_ctx_.init_device(cache_dir);
                // Re-apply immediately after Vulkan driver init (Adreno may alter thread comm).
                ptbf::vk::VkRenderer::name_current_render_thread();
            }
            if (active_window_ != nullptr) {
                ANativeWindow_release(active_window_);
                active_window_ = nullptr;
            }
            active_window_ = new_win;
            if (vk_ctx_.is_device_ready() && vk_ctx_.attach_surface(active_window_)) {
                ptbf::vk::VkRenderer::name_current_render_thread();
                std::shared_ptr<ptbf::vk::VkRenderer> local_renderer;
                {
                    std::lock_guard<std::mutex> lock(renderer_ptr_mu_);
                    local_renderer = renderer_;
                }
                if (local_renderer == nullptr) {
                    local_renderer = std::make_shared<ptbf::vk::VkRenderer>(vk_ctx_, atlas_);
                    if (local_renderer->init()) {
                        // Persist VkPipelineCache ONCE asynchronously on ptbf-vk-render (never on main/detach/pause).
                        vk_ctx_.save_pipeline_cache();
                    }
                    ptbf::vk::VkRenderer::verify_and_log_render_thread_name("init");
                    std::lock_guard<std::mutex> lock(renderer_ptr_mu_);
                    renderer_ = local_renderer;
                } else if (local_renderer->needs_pipeline_rebuild(vk_ctx_.swapchain_format())) {
                    local_renderer->rebuild_pipelines();
                    ptbf::vk::VkRenderer::name_current_render_thread();
                } else if (just_init_device) {
                    ptbf::vk::VkRenderer::verify_and_log_render_thread_name("init");
                }
                local_renderer->set_abort_flags(&detach_requested_, &render_paused_);
                local_renderer->reset_backpressure_state();
                float lw = static_cast<float>(w), lh = static_cast<float>(h);
                vk_ctx_.get_logical_extent(lw, lh);
                controller_.set_viewport_size(lw, lh, density_);
                controller_.bump_scene_generation();
                last_frame_ns_ = 0;
                consecutive_acquire_timeouts_ = 0u;
                consecutive_suboptimal_recreates_ = 0u;
                if (!detach_requested_.load(std::memory_order_acquire)) {
                    surface_attached_.store(true, std::memory_order_release);
                    reset_vsync_pacing();
                    adpf_.reset_frame_rate_cache();
                    if (!render_paused_.load(std::memory_order_acquire)) {
                        schedule_vsync_if_needed();
                    }
                }
            } else {
                surface_attached_.store(false, std::memory_order_release);
            }
        } else if (op == SurfaceOp::Resize && active_window_ != nullptr && vk_ctx_.is_device_ready()) {
            const VkExtent2D prev_ext = vk_ctx_.swapchain_extent();
            const VkSurfaceTransformFlagBitsKHR prev_tx = vk_ctx_.current_transform();
            const bool was_suboptimal = vk_ctx_.is_swapchain_suboptimal();
            if (vk_ctx_.recreate_swapchain(w, h)) {
                const VkExtent2D new_ext = vk_ctx_.swapchain_extent();
                const bool changed = was_suboptimal ||
                    new_ext.width != prev_ext.width ||
                    new_ext.height != prev_ext.height ||
                    vk_ctx_.current_transform() != prev_tx;
                if (renderer_ != nullptr && renderer_->needs_pipeline_rebuild(vk_ctx_.swapchain_format())) {
                    renderer_->rebuild_pipelines();
                }
                if (changed) {
                    float lw = static_cast<float>(w), lh = static_cast<float>(h);
                    vk_ctx_.get_logical_extent(lw, lh);
                    controller_.set_viewport_size(lw, lh, density_);
                    controller_.bump_scene_generation();
                    consecutive_acquire_timeouts_ = 0u;
                    consecutive_suboptimal_recreates_ = 0u;
                    if (surface_attached_.load(std::memory_order_acquire)) {
                        schedule_vsync_if_needed();
                    }
                }
            }
        } else if (op == SurfaceOp::Detach || detach_req) {
            surface_attached_.store(false, std::memory_order_release);
            reset_vsync_pacing();
            last_frame_ns_ = 0;
            consecutive_acquire_timeouts_ = 0u;
            consecutive_suboptimal_recreates_ = 0u;
            if (renderer_ != nullptr) {
                renderer_->reset_backpressure_state();
            }
            vk_ctx_.detach_surface();
            adpf_.reset_frame_rate_cache();
            if (active_window_ != nullptr) {
                ANativeWindow_release(active_window_);
                active_window_ = nullptr;
            }
            std::lock_guard<std::mutex> lock(state_mu_);
            detach_ack_done_ = ack_seq;
            detach_cv_.notify_all();
        }
    }

    ptbf::vk::FrameRenderStatus render_one_frame(
        std::int64_t now_ns,
        float dt_sec,
        bool animating,
        std::uint64_t target_gen
    ) {
        if (render_paused_.load(std::memory_order_acquire) ||
            detach_requested_.load(std::memory_order_acquire) ||
            !surface_attached_.load(std::memory_order_acquire) ||
            renderer_ == nullptr ||
            !vk_ctx_.has_swapchain() ||
            active_window_ == nullptr) {
            return ptbf::vk::FrameRenderStatus::Skipped;
        }
        const float headroom = adpf_.poll_thermal_headroom(now_ns);
        const bool throttled = adpf_.is_thermally_throttled();
        const float desired_hz = (animating || controller_.has_active_animation()) ? 120.0f : 0.0f;
        adpf_.apply_frame_rate_hint(active_window_, desired_hz, animating);

        const std::int64_t cpu_start_ns = now_monotonic_ns();
        controller_.build_frame_geometry(atlas_, throttled, geom_);

        std::uint64_t gpu_ns = 0;
        std::uint32_t draw_calls = 0;
        bool need_recreate = false;
        const float anim_time_s = static_cast<float>(now_ns - start_ns_) * 1e-9f;
        const auto render_status = renderer_->render_frame_ex(
            geom_, anim_time_s, density_, gpu_ns, draw_calls, need_recreate
        );

        if (render_status == ptbf::vk::FrameRenderStatus::TimedOut) {
            // Skip frame cleanly without wedging render thread; retry only while attached and under cap.
            if (surface_attached_.load(std::memory_order_acquire) && vk_ctx_.has_swapchain()) {
                ++consecutive_acquire_timeouts_;
                if (consecutive_acquire_timeouts_ >= kMaxConsecutiveAcquireTimeouts) {
                    __android_log_print(
                        ANDROID_LOG_WARN, kRendTag,
                        "vkAcquireNextImageKHR timed out %u times; pausing retries until next event",
                        consecutive_acquire_timeouts_
                    );
                }
            }
            return render_status;
        }

        if (render_status == ptbf::vk::FrameRenderStatus::Skipped) {
            return render_status;
        }

        if (render_status == ptbf::vk::FrameRenderStatus::Presented) {
            last_presented_generation_ = target_gen;
            consecutive_acquire_timeouts_ = 0u;
            if (!need_recreate) {
                consecutive_suboptimal_recreates_ = 0u;
            }
            if (render_paused_.load(std::memory_order_acquire)) {
                const std::uint32_t count =
                    paused_present_count_.fetch_add(1u, std::memory_order_acq_rel) + 1u;
                if (count > 1u && !paused_present_warned_.exchange(true, std::memory_order_acq_rel)) {
                    __android_log_print(
                        ANDROID_LOG_WARN, kRendTag,
                        "Presented %u frames while renderPaused_==true (expected 0)",
                        count
                    );
                }
            }
        }

        if (need_recreate && surface_attached_.load(std::memory_order_acquire) && active_window_ != nullptr) {
            const auto rw = static_cast<std::uint32_t>(std::max(1, ANativeWindow_getWidth(active_window_)));
            const auto rh = static_cast<std::uint32_t>(std::max(1, ANativeWindow_getHeight(active_window_)));
            if (vk_ctx_.recreate_swapchain(rw, rh) && renderer_->needs_pipeline_rebuild(vk_ctx_.swapchain_format())) {
                renderer_->rebuild_pipelines();
            }
            if (consecutive_suboptimal_recreates_ < 2u) {
                ++consecutive_suboptimal_recreates_;
                controller_.bump_scene_generation();
            }
        }

        const std::int64_t cpu_end_ns = now_monotonic_ns();
        const std::int64_t cpu_ns = cpu_end_ns - cpu_start_ns;
        adpf_.report_frame_duration(cpu_start_ns, cpu_ns, static_cast<std::int64_t>(gpu_ns), cpu_ns + static_cast<std::int64_t>(gpu_ns));

        std::lock_guard<std::mutex> lock(stats_mu_);
        stats_.cpu_frame_ms = static_cast<float>(cpu_ns) * 1e-6f;
        if (gpu_ns > 0) {
            stats_.gpu_frame_ms = static_cast<float>(gpu_ns) * 1e-6f;
        }
        stats_.fps = (dt_sec > 0.0001f && dt_sec < 0.5f) ? (1.0f / dt_sec) : 0.0f;
        stats_.thermal_headroom = headroom;
        stats_.target_hz = adpf_.current_target_hz();
        stats_.draw_calls = draw_calls;
        stats_.visible_rects = static_cast<std::uint32_t>(geom_.rects.size());
        stats_.coalesced_slices = geom_.coalesced_slice_count;
        stats_.vulkan_version = vk_ctx_.api_version();
        stats_.host_image_copy = vk_ctx_.use_host_image_copy() ? 1u : 0u;
        stats_.dynamic_rendering = vk_ctx_.use_dynamic_rendering() ? 1u : 0u;
        stats_.thermally_throttled = throttled ? 1u : 0u;
        return render_status;
    }

    void renderThreadMain() {
        ::prctl(PR_SET_NAME, "ptbf-vk-render", 0, 0, 0);
        (void)::pthread_setname_np(::pthread_self(), "ptbf-vk-render");
        // Strictly never attach this Vulkan render thread to JavaVM (zero JNI calls here).
        ALooper* looper = ALooper_prepare(ALOOPER_PREPARE_ALLOW_NON_CALLBACKS);
        if (looper != nullptr) {
            ALooper_acquire(looper);
            if (wake_fd_ >= 0) {
                ALooper_addFd(looper, wake_fd_, ALOOPER_POLL_CALLBACK, ALOOPER_EVENT_INPUT, &RendererEngine::on_wake_fd, this);
            }
            std::lock_guard<std::mutex> llock(looper_mu_);
            render_looper_.store(looper, std::memory_order_release);
        }
        start_ns_ = now_monotonic_ns();
        adpf_.init_for_render_thread(current_tid(), 8'333'333LL);

        while (!stop_requested_.load(std::memory_order_acquire)) {
            drain_wake_fd();
            process_surface_ops();
            if (stop_requested_.load(std::memory_order_acquire)) {
                break;
            }

            // Drain staged viewport buffers strictly on ptbf-vk-render (pre-surface fallback first
            // to preserve chronological order across initial surface attach).
            const bool drained_fb = drain_fallback_viewport();
            const bool drained_vk = (renderer_ != nullptr) &&
                                    renderer_->drain_pending_viewport_buffer(controller_);
            if (drained_fb || drained_vk) {
                consecutive_acquire_timeouts_ = 0u;
            }

            // Seamless Timeline <-> Flamegraph switch: clear only transient CPU draw lists,
            // preserving swapchain, pipelines, SSBOs, and font atlas (zero stall).
            const std::int32_t switched_mode = pending_mode_switch_.exchange(-1, std::memory_order_acq_rel);
            if (switched_mode >= 0) {
                geom_.rects.clear();
                geom_.lines.clear();
                geom_.glyphs.clear();
                geom_.input_slice_count = 0u;
                geom_.visible_slice_count = 0u;
                geom_.coalesced_slice_count = 0u;
                if (renderer_ != nullptr) {
                    renderer_->on_render_mode_switched(switched_mode);
                }
                controller_.bump_scene_generation();
            }

            const bool paused = render_paused_.load(std::memory_order_acquire);
            if (!paused && resume_needs_redraw_.exchange(false, std::memory_order_acq_rel)) {
                consecutive_acquire_timeouts_ = 0u;
                reset_vsync_pacing();
                controller_.bump_scene_generation();
            }
            const bool attached = surface_attached_.load(std::memory_order_acquire) &&
                                  !detach_requested_.load(std::memory_order_acquire) &&
                                  vk_ctx_.has_swapchain() &&
                                  renderer_ != nullptr;
            if (attached && !paused) {
                const bool need_draw = controller_.has_pending_input() ||
                                       controller_.scene_generation() != last_presented_generation_ ||
                                       controller_.has_active_animation();
                if (need_draw) {
                    // Anti-wedge guard only if a driver/display drops a Choreographer callback.
                    if (vsync_pending_.load(std::memory_order_acquire) &&
                        !vsync_fired_.load(std::memory_order_acquire)) {
                        const std::int64_t posted_ns = vsync_post_time_ns_.load(std::memory_order_acquire);
                        if (posted_ns > 0 && (now_monotonic_ns() - posted_ns) >= kVsyncWatchdogNs) {
                            vsync_pending_.store(false, std::memory_order_release);
                            vsync_post_time_ns_.store(0, std::memory_order_release);
                            vsync_fired_.store(true, std::memory_order_release);
                        }
                    }

                    // Strict 1-frame-per-vsync + generation gate: drain batched wait-free touch inputs
                    // ONCE per vsync and NEVER call vkAcquireNextImageKHR/vkQueuePresentKHR unless
                    // scene_generation_ != last_presented_generation_.
                    if (vsync_fired_.exchange(false, std::memory_order_acq_rel)) {
                        if (render_paused_.load(std::memory_order_acquire) ||
                            detach_requested_.load(std::memory_order_acquire) ||
                            !surface_attached_.load(std::memory_order_acquire) ||
                            stop_requested_.load(std::memory_order_acquire)) {
                            continue;
                        }
                        const std::int64_t frame_now_ns = now_monotonic_ns();
                        const std::int64_t vsync_ts_ns =
                            last_vsync_frame_time_ns_.load(std::memory_order_acquire);
                        const std::int64_t prev_vsync_ns =
                            last_presented_vsync_ns_.load(std::memory_order_relaxed);
                        const float target_hz = adpf_.current_target_hz();
                        const std::int64_t min_vsync_gap_ns =
                            (target_hz >= 50.0f && target_hz < 90.0f) ? 13'000'000LL : 6'500'000LL;
                        const bool same_vsync_ts =
                            (vsync_ts_ns > 0 && prev_vsync_ns > 0 && vsync_ts_ns <= prev_vsync_ns);
                        const bool too_soon_start =
                            (last_present_start_ns_ > 0 &&
                             (frame_now_ns - last_present_start_ns_) < min_vsync_gap_ns);
                        const bool too_soon_done =
                            (last_present_done_ns_ > 0 &&
                             (frame_now_ns - last_present_done_ns_) < 3'000'000LL);
                        if (same_vsync_ts || too_soon_start || too_soon_done) {
                            schedule_vsync_if_needed();
                            if (!detach_requested_.load(std::memory_order_acquire) &&
                                !render_paused_.load(std::memory_order_acquire) &&
                                !stop_requested_.load(std::memory_order_acquire)) {
                                ALooper_pollOnce(8, nullptr, nullptr, nullptr);
                            }
                            continue;
                        }

                        (void)controller_.drain_pending_inputs();
                        const float dt_sec = (last_frame_ns_ > 0)
                            ? static_cast<float>(frame_now_ns - last_frame_ns_) * 1e-9f
                            : 0.008333f;
                        last_frame_ns_ = frame_now_ns;
                        const bool animating = controller_.step_physics(dt_sec);
                        const std::uint64_t current_gen = controller_.scene_generation();

                        // Adaptive BLAST backpressure pacer: after any >4.5 ms acquire, acquire timeout,
                        // or >8 ms present, drain touch atomics on this vsync WITHOUT calling
                        // vkAcquireNextImageKHR or vkQueuePresentKHR so SurfaceFlinger drains 1 full vsync.
                        if (renderer_->consume_backpressure_skip_vsync()) {
                            if (current_gen != last_presented_generation_ ||
                                animating ||
                                controller_.has_pending_input()) {
                                schedule_vsync_if_needed();
                                if (!detach_requested_.load(std::memory_order_acquire) &&
                                    !render_paused_.load(std::memory_order_acquire) &&
                                    !stop_requested_.load(std::memory_order_acquire)) {
                                    ALooper_pollOnce(16, nullptr, nullptr, nullptr);
                                }
                                continue;
                            }
                            (void)controller_.consume_dirty();
                            last_frame_ns_ = 0;
                            if (active_window_ != nullptr) {
                                adpf_.apply_frame_rate_hint(active_window_, 0.0f, false);
                            }
                        } else if (current_gen == last_presented_generation_) {
                            if (animating || controller_.has_pending_input()) {
                                // Still accumulating sub-0.25 px motion or pending input: tick next vsync
                                // WITHOUT acquiring/presenting a duplicate frame.
                                schedule_vsync_if_needed();
                                if (!detach_requested_.load(std::memory_order_acquire) &&
                                    !render_paused_.load(std::memory_order_acquire) &&
                                    !stop_requested_.load(std::memory_order_acquire)) {
                                    ALooper_pollOnce(16, nullptr, nullptr, nullptr);
                                }
                                continue;
                            }
                            // True 0 FPS idle: nothing visibly changed and animation settled.
                            (void)controller_.consume_dirty();
                            last_frame_ns_ = 0;
                            if (active_window_ != nullptr) {
                                adpf_.apply_frame_rate_hint(active_window_, 0.0f, false);
                            }
                        } else {
                            last_present_start_ns_ = frame_now_ns;
                            (void)controller_.consume_dirty();
                            const auto status = render_one_frame(frame_now_ns, dt_sec, animating, current_gen);
                            if (status == ptbf::vk::FrameRenderStatus::Presented) {
                                last_present_done_ns_ = now_monotonic_ns();
                                if (vsync_ts_ns > 0) {
                                    last_presented_vsync_ns_.store(vsync_ts_ns, std::memory_order_release);
                                }
                            }
                            if (detach_requested_.load(std::memory_order_acquire) ||
                                stop_requested_.load(std::memory_order_acquire)) {
                                continue;
                            }
                            if (status == ptbf::vk::FrameRenderStatus::Skipped) {
                                // Backpressure skip after >8 ms vkQueuePresentKHR: retry cleanly next vsync.
                                if (!render_paused_.load(std::memory_order_acquire) &&
                                    surface_attached_.load(std::memory_order_acquire)) {
                                    schedule_vsync_if_needed();
                                    ALooper_pollOnce(16, nullptr, nullptr, nullptr);
                                    continue;
                                }
                            } else if (status == ptbf::vk::FrameRenderStatus::TimedOut) {
                                if (!render_paused_.load(std::memory_order_acquire) &&
                                    surface_attached_.load(std::memory_order_acquire) &&
                                    consecutive_acquire_timeouts_ < kMaxConsecutiveAcquireTimeouts) {
                                    schedule_vsync_if_needed();
                                    ALooper_pollOnce(16, nullptr, nullptr, nullptr);
                                    continue;
                                }
                            } else if ((controller_.has_pending_input() ||
                                        controller_.has_active_animation() ||
                                        controller_.scene_generation() != last_presented_generation_) &&
                                       !render_paused_.load(std::memory_order_acquire) &&
                                       surface_attached_.load(std::memory_order_acquire)) {
                                schedule_vsync_if_needed();
                                ALooper_pollOnce(16, nullptr, nullptr, nullptr);
                                continue;
                            } else {
                                // Animation settled and frame presented: cease vsync callbacks & drop ARR hint to 0 Hz.
                                renderer_->reset_backpressure_state();
                                last_frame_ns_ = 0;
                                if (active_window_ != nullptr) {
                                    adpf_.apply_frame_rate_hint(active_window_, 0.0f, false);
                                }
                            }
                        }
                    } else {
                        schedule_vsync_if_needed();
                        if (!detach_requested_.load(std::memory_order_acquire) &&
                            !stop_requested_.load(std::memory_order_acquire)) {
                            ALooper_pollOnce(16, nullptr, nullptr, nullptr);
                        }
                        continue;
                    }
                } else {
                    // Idle: discard any trailing vsync tick, stop requesting callbacks, and drop ARR to 0 Hz.
                    vsync_fired_.store(false, std::memory_order_release);
                    renderer_->reset_backpressure_state();
                    last_frame_ns_ = 0;
                    if (active_window_ != nullptr) {
                        adpf_.apply_frame_rate_hint(active_window_, 0.0f, false);
                    }
                }
            } else {
                if (controller_.has_pending_input()) {
                    (void)controller_.drain_pending_inputs();
                }
                reset_vsync_pacing();
                last_frame_ns_ = 0;
                if (paused && active_window_ != nullptr) {
                    adpf_.apply_frame_rate_hint(active_window_, 0.0f, false);
                }
            }

            if (detach_requested_.load(std::memory_order_acquire) ||
                stop_requested_.load(std::memory_order_acquire)) {
                continue;
            }
            // True infinite event-driven sleep woken in < 0.05 ms by ALooper_wake / eventfd.
            ALooper_pollOnce(-1, nullptr, nullptr, nullptr);
        }

        // Full teardown strictly on nativeDestroy / process exit.
        surface_attached_.store(false, std::memory_order_release);
        std::shared_ptr<ptbf::vk::VkRenderer> local_renderer;
        {
            std::lock_guard<std::mutex> lock(renderer_ptr_mu_);
            local_renderer = std::move(renderer_);
        }
        if (local_renderer != nullptr) {
            local_renderer->shutdown();
            local_renderer.reset();
        }
        vk_ctx_.shutdown();
        if (active_window_ != nullptr) {
            ANativeWindow_release(active_window_);
            active_window_ = nullptr;
        }
        adpf_.shutdown();
        ALooper* looper_to_release = nullptr;
        {
            std::lock_guard<std::mutex> llock(looper_mu_);
            looper_to_release = render_looper_.exchange(nullptr, std::memory_order_acq_rel);
        }
        if (looper_to_release != nullptr) {
            if (wake_fd_ >= 0) {
                ALooper_removeFd(looper_to_release, wake_fd_);
            }
            ALooper_release(looper_to_release);
        }
        {
            std::lock_guard<std::mutex> lock(state_mu_);
            detach_ack_done_ = detach_ack_target_;
            detach_cv_.notify_all();
        }
    }

    ptbf::font::AtlasData atlas_;
    ptbf::timeline::TimelineController controller_;
    ptbf::timeline::FrameGeometry geom_;
    ptbf::vk::VkContext vk_ctx_;
    mutable std::mutex renderer_ptr_mu_;
    std::shared_ptr<ptbf::vk::VkRenderer> renderer_;
    ptbf::pacing::AdpfArrManager adpf_;

    static constexpr std::uint32_t kFallbackSlotCount = 3u;
    static constexpr std::uint32_t kNoFallbackSlot = 0xFFFFFFFFu;

    mutable std::mutex fallback_upload_mutex_;
    mutable std::mutex fallback_slot_mutex_;
    std::array<std::vector<std::uint8_t>, kFallbackSlotCount> fallback_staging_{};
    std::array<std::size_t, kFallbackSlotCount> fallback_sizes_{};
    std::uint32_t fallback_active_slot_ = kNoFallbackSlot;
    std::uint32_t fallback_draining_slot_ = kNoFallbackSlot;
    std::uint32_t fallback_pending_slot_ = kNoFallbackSlot;
    std::atomic<bool> has_fallback_pending_{ false };
    std::chrono::steady_clock::time_point fallback_last_log_time_{};
    bool fallback_has_logged_ = false;
    bool fallback_last_logged_flame_mode_ = false;

    std::mutex state_mu_;
    std::condition_variable detach_cv_;
    std::mutex looper_mu_;
    std::atomic<ALooper*> render_looper_{ nullptr };
    std::atomic<bool> thread_running_{ false };
    std::atomic<bool> stop_requested_{ false };
    std::atomic<bool> detach_requested_{ false };
    std::atomic<bool> surface_attached_{ false };
    std::atomic<bool> caller_paused_{ false };
    std::atomic<bool> render_paused_{ false };
    std::atomic<std::uint32_t> paused_present_count_{ 0u };
    std::atomic<bool> paused_present_warned_{ false };
    std::atomic<bool> resume_needs_redraw_{ false };
    std::atomic<bool> vsync_pending_{ false };
    std::atomic<bool> vsync_fired_{ false };
    std::atomic<std::int64_t> vsync_post_time_ns_{ 0 };
    std::atomic<std::int64_t> last_vsync_frame_time_ns_{ 0 };
    std::atomic<std::int64_t> last_presented_vsync_ns_{ 0 };
    std::int64_t last_present_start_ns_ = 0;
    std::int64_t last_present_done_ns_ = 0;
    std::atomic<std::int32_t> pending_mode_switch_{ -1 };
    int wake_fd_ = -1;
    std::thread render_thread_;

    std::string cache_dir_;
    float density_ = 2.75f;
    SurfaceOp surface_op_ = SurfaceOp::None;
    ANativeWindow* pending_window_ = nullptr;
    ANativeWindow* active_window_ = nullptr;
    std::uint32_t pending_width_ = 0;
    std::uint32_t pending_height_ = 0;
    std::uint64_t detach_ack_target_ = 0;
    std::uint64_t detach_ack_done_ = 0;
    int trim_pending_level_ = -1;
    std::uint32_t consecutive_acquire_timeouts_ = 0u;
    std::uint32_t consecutive_suboptimal_recreates_ = 0u;

    std::int64_t start_ns_ = 0;
    std::int64_t last_frame_ns_ = 0;
    std::uint64_t last_presented_generation_ = 0u;

    mutable std::mutex stats_mu_;
    ptbf::timeline::PerfStats stats_{};
};

std::mutex g_engine_mu;
std::shared_ptr<RendererEngine> g_engine;
std::atomic<RendererEngine*> g_engine_raw{ nullptr };

std::shared_ptr<RendererEngine> get_engine_ptr() {
    std::lock_guard<std::mutex> lock(g_engine_mu);
    if (!g_engine) {
        g_engine = std::make_shared<RendererEngine>();
        g_engine_raw.store(g_engine.get(), std::memory_order_release);
    }
    return g_engine;
}

std::shared_ptr<RendererEngine> try_get_engine_ptr() noexcept {
    std::lock_guard<std::mutex> lock(g_engine_mu);
    return g_engine;
}

RendererEngine& get_engine() {
    RendererEngine* raw = g_engine_raw.load(std::memory_order_acquire);
    if (raw != nullptr) {
        return *raw;
    }
    return *get_engine_ptr();
}

} // namespace

extern "C" {

JNIEXPORT jint JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeProbeVulkanVersion(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        ptbf::vk::VulkanLoader loader;
        const std::uint32_t ver = loader.probe_version();
        loader.unload();
        return static_cast<jint>(ver);
    } catch (...) {
        return 0;
    }
}

JNIEXPORT jlong JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeQueryRuntimePageSize(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        return static_cast<jlong>(ptbf::mem::runtime_page_size());
    } catch (...) {
        return 0;
    }
}

JNIEXPORT jlong JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeEmbeddedShaderWordCount(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        const std::size_t words =
            ptbugfinder::shaders::kSLICE_VERT_SPV.size() + ptbugfinder::shaders::kSLICE_FRAG_SPV.size() +
            ptbugfinder::shaders::kLINE_VERT_SPV.size() + ptbugfinder::shaders::kLINE_FRAG_SPV.size() +
            ptbugfinder::shaders::kTEXT_VERT_SPV.size() + ptbugfinder::shaders::kTEXT_FRAG_SPV.size();
        return static_cast<jlong>(words);
    } catch (...) {
        return 0;
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeInit(
    JNIEnv* env, jobject /*thiz*/, jstring cache_dir, jfloat density
) {
    try {
        get_engine().init(jstring_to_utf8(env, cache_dir), static_cast<float>(density));
    } catch (...) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "nativeInit caught exception");
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSurfaceCreated(
    JNIEnv* env, jobject /*thiz*/, jobject surface, jint width, jint height
) {
    try {
        if (env == nullptr || surface == nullptr) return;
        ANativeWindow* win = ANativeWindow_fromSurface(env, surface);
        if (win == nullptr) return;
        get_engine().attach_surface(
            win,
            static_cast<std::uint32_t>(width > 0 ? width : ANativeWindow_getWidth(win)),
            static_cast<std::uint32_t>(height > 0 ? height : ANativeWindow_getHeight(win))
        );
        ANativeWindow_release(win);
    } catch (...) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "nativeSurfaceCreated caught exception");
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSurfaceChanged(
    JNIEnv* /*env*/, jobject /*thiz*/, jint width, jint height, jfloat density
) {
    try {
        if (width <= 1 || height <= 1) {
            return;
        }
        get_engine().surface_changed(
            static_cast<std::uint32_t>(width),
            static_cast<std::uint32_t>(height),
            static_cast<float>(density)
        );
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSurfaceDestroyed(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        if (auto eng = try_get_engine_ptr()) {
            eng->detach_surface();
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeDetachSurface(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        if (auto eng = try_get_engine_ptr()) {
            eng->detach_surface();
        }
    } catch (...) {
    }
}

JNIEXPORT jboolean JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeUploadViewportBuffer(
    JNIEnv* env, jobject /*thiz*/, jobject direct_buffer, jint byte_length
) {
    try {
        if (env == nullptr || direct_buffer == nullptr || byte_length <= 0) {
            return JNI_FALSE;
        }
        void* addr = env->GetDirectBufferAddress(direct_buffer);
        const jlong cap = env->GetDirectBufferCapacity(direct_buffer);
        if (addr == nullptr || cap < static_cast<jlong>(byte_length)) {
            return JNI_FALSE;
        }
        return get_engine().upload_viewport(addr, static_cast<std::size_t>(byte_length)) ? JNI_TRUE : JNI_FALSE;
    } catch (...) {
        return JNI_FALSE;
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSetViewMode(
    JNIEnv* /*env*/, jobject /*thiz*/, jint mode
) {
    try {
        get_engine().set_view_mode(static_cast<std::int32_t>(mode));
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSetRenderPaused(
    JNIEnv* /*env*/, jobject /*thiz*/, jboolean paused
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) {
            return;
        }
        eng->set_render_paused(paused == JNI_TRUE);
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSetInputLocked(
    JNIEnv* /*env*/, jobject /*thiz*/, jboolean locked
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) return;
        const bool is_locked = (locked == JNI_TRUE);
        eng->controller().set_input_locked(is_locked);
        if (is_locked) {
            eng->wake_fast();
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeOnScroll(
    JNIEnv* /*env*/, jobject /*thiz*/, jfloat dx_px, jfloat dy_px
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) return;
        if (eng->controller().enqueue_scroll(static_cast<float>(dx_px), static_cast<float>(dy_px))) {
            eng->wake_fast();
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeOnPan(
    JNIEnv* /*env*/, jobject /*thiz*/, jfloat dx_px, jfloat dy_px
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) return;
        if (eng->controller().enqueue_pan(static_cast<float>(dx_px), static_cast<float>(dy_px))) {
            eng->wake_fast();
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeOnPinchZoom(
    JNIEnv* /*env*/, jobject /*thiz*/, jfloat focal_x_px, jfloat scale_factor
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) return;
        if (eng->controller().enqueue_pinch_zoom(static_cast<float>(focal_x_px), static_cast<float>(scale_factor))) {
            eng->wake_fast();
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeOnFling(
    JNIEnv* /*env*/, jobject /*thiz*/, jfloat velocity_x, jfloat velocity_y
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) return;
        if (eng->controller().enqueue_fling(static_cast<float>(velocity_x), static_cast<float>(velocity_y))) {
            eng->wake_fast();
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeAreaSelect(
    JNIEnv* /*env*/, jobject /*thiz*/, jint phase, jfloat x_px, jfloat y_px
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) return;
        if (eng->controller().enqueue_area_select(
                static_cast<int>(phase),
                static_cast<float>(x_px),
                static_cast<float>(y_px))) {
            eng->wake_fast();
        }
    } catch (...) {
    }
}

JNIEXPORT jlongArray JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeHitTest(
    JNIEnv* env, jobject /*thiz*/, jfloat x_px, jfloat y_px
) {
    try {
        if (env == nullptr) return nullptr;
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        ptbf::timeline::HitResult hit{};
        if (eng != nullptr) {
            // Reads ONLY lightweight hit_snapshot_mutex_ (< 0.05 ms), NEVER contending with
            // build_frame_geometry(), vkAcquireNextImageKHR, or vkQueuePresentKHR.
            hit = eng->controller().hit_test(static_cast<float>(x_px), static_cast<float>(y_px));
            if (hit.item_type != ptbf::proto::kHitNone) {
                if (eng->controller().enqueue_selection(hit.item_type, hit.item_id, hit.ts_ns)) {
                    eng->wake_fast();
                }
            } else {
                // Empty-space tap clears active selection highlight so info drawer dismisses cleanly.
                if (eng->controller().enqueue_selection(ptbf::proto::kHitNone, -1, -1)) {
                    eng->wake_fast();
                }
            }
        }
        jlong out[4] = {
            static_cast<jlong>(hit.item_type),
            static_cast<jlong>(hit.item_id),
            static_cast<jlong>(hit.track_id),
            static_cast<jlong>(hit.ts_ns),
        };
        jlongArray arr = env->NewLongArray(4);
        if (arr != nullptr) {
            env->SetLongArrayRegion(arr, 0, 4, out);
        }
        return arr;
    } catch (...) {
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeFocusRange(
    JNIEnv* /*env*/, jobject /*thiz*/, jlong ts_start_ns, jlong ts_end_ns, jlong track_id
) {
    try {
        auto& eng = get_engine();
        const std::uint64_t gen_before = eng.controller().scene_generation();
        eng.controller().focus_range(
            static_cast<std::int64_t>(ts_start_ns),
            static_cast<std::int64_t>(ts_end_ns),
            static_cast<std::int64_t>(track_id)
        );
        eng.wake_if_scene_changed(gen_before);
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeZoomByFactor(
    JNIEnv* /*env*/, jobject /*thiz*/, jfloat factor
) {
    try {
        auto& eng = get_engine();
        if (eng.controller().zoom_by_factor(static_cast<float>(factor))) {
            eng.wake_if_scene_changed(0u);
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeResetViewport(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        auto& eng = get_engine();
        const std::uint64_t gen_before = eng.controller().scene_generation();
        eng.controller().reset_viewport();
        eng.wake_if_scene_changed(gen_before);
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeFocusBug(
    JNIEnv* /*env*/, jobject /*thiz*/, jlong ts_ns, jlong dur_ns, jlong track_id
) {
    try {
        auto& eng = get_engine();
        const std::uint64_t gen_before = eng.controller().scene_generation();
        eng.controller().focus_bug(
            static_cast<std::int64_t>(ts_ns),
            static_cast<std::int64_t>(dur_ns),
            static_cast<std::int64_t>(track_id)
        );
        eng.wake_if_scene_changed(gen_before);
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeSetTrackGutterVisible(
    JNIEnv* /*env*/, jobject /*thiz*/, jboolean visible
) {
    try {
        auto& eng = get_engine();
        const std::uint64_t gen_before = eng.controller().scene_generation();
        eng.controller().set_track_gutter_visible(visible == JNI_TRUE);
        eng.wake_if_scene_changed(gen_before);
    } catch (...) {
    }
}

JNIEXPORT jlongArray JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeGetViewRange(
    JNIEnv* env, jobject /*thiz*/
) {
    try {
        if (env == nullptr) return nullptr;
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        const auto w = (eng != nullptr)
            ? eng->controller().get_viewport_window_fast()
            : ptbf::timeline::ViewportWindow{};
        jlong out[2] = {
            static_cast<jlong>(w.view_start_ns),
            static_cast<jlong>(w.view_end_ns),
        };
        jlongArray arr = env->NewLongArray(2);
        if (arr != nullptr) {
            env->SetLongArrayRegion(arr, 0, 2, out);
        }
        return arr;
    } catch (...) {
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeGetViewportWindow(
    JNIEnv* env, jobject /*thiz*/, jlongArray out_bounds
) {
    try {
        if (env == nullptr || out_bounds == nullptr) return;
        const jsize len = env->GetArrayLength(out_bounds);
        if (len < 6) return;
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        const auto w = (eng != nullptr)
            ? eng->controller().get_viewport_window_fast()
            : ptbf::timeline::ViewportWindow{};
        jlong buf[6] = {
            static_cast<jlong>(w.view_start_ns),
            static_cast<jlong>(w.view_end_ns),
            float_to_jlong_bits(w.scroll_y_px),
            static_cast<jlong>(w.area_start_ns),
            static_cast<jlong>(w.area_end_ns),
            w.needs_refresh ? 1L : 0L,
        };
        env->SetLongArrayRegion(out_bounds, 0, 6, buf);
    } catch (...) {
    }
}

JNIEXPORT jboolean JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeNeedsViewportRefresh(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        RendererEngine* eng = g_engine_raw.load(std::memory_order_acquire);
        if (eng == nullptr) {
            return JNI_FALSE;
        }
        return eng->controller().needs_viewport_refresh_fast() ? JNI_TRUE : JNI_FALSE;
    } catch (...) {
        return JNI_FALSE;
    }
}

JNIEXPORT jfloatArray JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeGetPerfStats(
    JNIEnv* env, jobject /*thiz*/
) {
    try {
        if (env == nullptr) return nullptr;
        const auto s = get_engine().stats();
        jfloat out[12] = {
            s.fps,
            s.cpu_frame_ms,
            s.gpu_frame_ms,
            s.thermal_headroom,
            s.target_hz,
            static_cast<jfloat>(s.draw_calls),
            static_cast<jfloat>(s.visible_rects),
            static_cast<jfloat>(s.coalesced_slices),
            static_cast<jfloat>(VK_API_VERSION_MAJOR(s.vulkan_version)),
            static_cast<jfloat>(VK_API_VERSION_MINOR(s.vulkan_version)),
            static_cast<jfloat>(s.host_image_copy),
            static_cast<jfloat>(s.thermally_throttled),
        };
        jfloatArray arr = env->NewFloatArray(12);
        if (arr != nullptr) {
            env->SetFloatArrayRegion(arr, 0, 12, out);
        }
        return arr;
    } catch (...) {
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeOnTrimMemory(
    JNIEnv* /*env*/, jobject /*thiz*/, jint level
) {
    try {
        if (auto eng = try_get_engine_ptr()) {
            eng->trim_memory(static_cast<int>(level));
        }
    } catch (...) {
    }
}

JNIEXPORT void JNICALL
Java_com_perfetto_ptbugfinder_nativebridge_NativeRendererBridge_nativeDestroy(
    JNIEnv* /*env*/, jobject /*thiz*/
) {
    try {
        std::shared_ptr<RendererEngine> local;
        {
            std::lock_guard<std::mutex> lock(g_engine_mu);
            g_engine_raw.store(nullptr, std::memory_order_release);
            local = std::move(g_engine);
        }
        if (local) {
            local->shutdown();
        }
    } catch (...) {
    }
}

} // extern "C"
