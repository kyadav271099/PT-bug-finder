#ifndef PTBUGFINDER_VK_RENDERER_HPP
#define PTBUGFINDER_VK_RENDERER_HPP

#include "font_atlas.hpp"
#include "timeline_controller.hpp"
#include "vk_context.hpp"

#include <array>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <mutex>
#include <vector>

namespace ptbf::vk {

inline constexpr std::uint32_t kMaxFramesInFlight = 1u;
inline constexpr std::uint64_t kAcquireTimeoutNs = 8'000'000ULL;  // 8 ms non-blocking acquire timeout
inline constexpr std::uint64_t kFenceTimeoutNs = 8'000'000ULL;    // 8 ms non-blocking fence timeout
inline constexpr double kAcquireBackpressureThresholdMs = 3.0;    // >3.0 ms acquire skips next vsync
inline constexpr std::int64_t kPresentBackpressureThresholdNs = 8'000'000LL; // 8 ms present backpressure cutoff

struct PushConstants {
    float viewport_w;
    float viewport_h;
    float pre_col0_x;
    float pre_col0_y;
    float pre_col1_x;
    float pre_col1_y;
    float time_sec;
    float density;
};
static_assert(sizeof(PushConstants) == 32, "PushConstants must be 32 bytes");

struct MappedSsbo {
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    void* mapped = nullptr;
    std::size_t capacity_bytes = 0;
};

enum class FrameRenderStatus : std::uint8_t {
    Presented = 0,
    TimedOut,
    SwapchainOutOfDate,
    Skipped,
    Error,
};

struct FrameResources {
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    VkSemaphore image_available = VK_NULL_HANDLE;
    VkSemaphore render_finished = VK_NULL_HANDLE;
    VkFence in_flight = VK_NULL_HANDLE;
    VkDescriptorSet desc_set = VK_NULL_HANDLE;
    MappedSsbo rect_ssbo{};
    MappedSsbo line_ssbo{};
    MappedSsbo glyph_ssbo{};
    bool query_written = false;
    bool fence_submitted = false;
};

/// Pure Vulkan instanced timeline & flamegraph renderer (<= 3 draw calls/frame).
/// Pipelines, descriptor pools/sets, double-buffered persistently mapped SSBOs, and the
/// embedded SDF glyph atlas stay alive across surface detach/re-attach and mode-switch cycles
/// and are destroyed strictly during `shutdown()` (app exit / `nativeDestroy`).
class VkRenderer {
public:
    VkRenderer(VkContext& ctx, const font::AtlasData& atlas);
    ~VkRenderer() noexcept;

    VkRenderer(const VkRenderer&) = delete;
    VkRenderer& operator=(const VkRenderer&) = delete;

    bool init();
    bool rebuild_pipelines();
    void shutdown() noexcept;

    /// Returns true if pipelines must be rebuilt for the current swapchain/render pass.
    [[nodiscard]] bool needs_pipeline_rebuild(VkFormat swapchain_fmt) const noexcept {
        return !initialized_ || !ctx_.use_dynamic_rendering() || pipeline_format_ != swapchain_fmt;
    }

    [[nodiscard]] VkFormat pipeline_format() const noexcept { return pipeline_format_; }
    [[nodiscard]] bool is_initialized() const noexcept { return initialized_; }

    /// Names the calling Vulkan render thread for clean Perfetto/systrace profiling.
    static void name_current_render_thread() noexcept;

    /// Verifies `PR_GET_NAME`, re-applies `ptbf-vk-render` if altered by driver init, and logs once.
    static void verify_and_log_render_thread_name(const char* phase) noexcept;

    /// Seamless TIMELINE <-> FLAMEGRAPH switch keeping swapchain, pipelines, SSBOs, and font atlas intact.
    void on_render_mode_switched(std::int32_t mode) noexcept;

    /// Registers lock-free pause/detach abort flags checked immediately before/after acquire and before present.
    void set_abort_flags(
        const std::atomic<bool>* detach_requested,
        const std::atomic<bool>* render_paused
    ) noexcept {
        abort_detach_requested_ = detach_requested;
        abort_render_paused_ = render_paused;
    }

    /// Resets transient acquire/present backpressure state on surface attach/detach.
    void reset_backpressure_state() noexcept;
    [[nodiscard]] std::int64_t last_present_duration_ns() const noexcept { return last_present_duration_ns_; }
    [[nodiscard]] double last_acquire_duration_ms() const noexcept { return last_acquire_duration_ms_; }
    [[nodiscard]] std::uint32_t backpressure_skip_vsyncs() const noexcept { return backpressure_skip_vsyncs_; }
    [[nodiscard]] bool is_backpressure_skip_pending() const noexcept {
        return skip_next_present_for_backpressure_ || backpressure_skip_vsyncs_ > 0u;
    }
    [[nodiscard]] bool frame_submitted_since_wait() const noexcept {
        return frame_submitted_since_wait_;
    }
    /// Consumes one adaptive BLAST backpressure skip vsync; returns true if the caller should drain
    /// touch atomics on this vsync WITHOUT calling vkAcquireNextImageKHR or vkQueuePresentKHR.
    bool consume_backpressure_skip_vsync() noexcept {
        if (backpressure_skip_vsyncs_ > 0u) {
            --backpressure_skip_vsyncs_;
            skip_next_present_for_backpressure_ = (backpressure_skip_vsyncs_ > 0u);
            last_present_duration_ns_ = 0;
            return true;
        }
        if (skip_next_present_for_backpressure_) {
            skip_next_present_for_backpressure_ = false;
            last_present_duration_ns_ = 0;
            return true;
        }
        return false;
    }

    /// Uploads geometry and submits one frame using strict 1-frame-in-flight 8 ms fence/acquire
    /// timeouts, adaptive >3.0 ms acquire / >8 ms present backpressure skipping, and immediate
    /// abort on detachRequested_/renderPaused_. Callers MUST gate submissions on AChoreographer
    /// vsync ticks and `scene_generation() != last_presented_generation_` so at most one frame
    /// per vsync is presented and idle surfaces submit zero frames.
    FrameRenderStatus render_frame_ex(
        const timeline::FrameGeometry& geom,
        float time_sec,
        float density,
        std::uint64_t& out_gpu_duration_ns,
        std::uint32_t& out_draw_calls,
        bool& out_need_recreate_swapchain
    );

    /// Convenience wrapper returning true only when a frame was presented.
    bool render_frame(
        const timeline::FrameGeometry& geom,
        float time_sec,
        float density,
        std::uint64_t& out_gpu_duration_ns,
        std::uint32_t& out_draw_calls,
        bool& out_need_recreate_swapchain
    );

    /// Non-blocking try-swap staging upload into the spare mailbox slot (never stalls `main` or
    /// `ptbf-vk-render`). Supports packets up to `ptbf::proto::kMaxViewportBufferBytes` (8 MiB),
    /// logs exact rejection reasons on invalid buffers, and rate-limits info logs to <= 1 per 3.0 s
    /// (except first upload or Timeline <-> Flamegraph mode switch).
    bool submit_viewport_buffer(
        const void* data,
        std::size_t byte_len,
        timeline::TimelineController& controller
    );

    /// Drains the latest staged viewport packet into `controller` strictly on `ptbf-vk-render`.
    bool drain_pending_viewport_buffer(timeline::TimelineController& controller);

    /// Returns true if a validated viewport packet is waiting in the staging mailbox.
    [[nodiscard]] bool has_pending_viewport_buffer() const noexcept {
        return has_pending_viewport_.load(std::memory_order_acquire);
    }

    /// Trims oversized SSBO and staging buffers on heavy memory pressure (level >= 40).
    void trim_buffers();

private:
    bool create_command_pool();
    bool create_atlas_texture();
    bool upload_atlas_host_copy();
    bool upload_atlas_staging();
    bool create_descriptor_layout_and_pool();
    bool create_frame_resources();
    bool create_pipeline_layout();
    bool create_graphics_pipelines();
    void destroy_pipelines() noexcept;
    void destroy_ssbo(MappedSsbo& s) noexcept;
    bool ensure_ssbo_capacity(MappedSsbo& s, std::size_t needed_bytes, VkDescriptorSet ds, std::uint32_t binding);
    VkShaderModule create_shader_module(const std::uint32_t* words, std::size_t word_count);
    void transition_image_layout(VkCommandBuffer cmd, VkImage image, VkImageLayout old_l, VkImageLayout new_l,
                                 VkPipelineStageFlags src_stage, VkPipelineStageFlags dst_stage,
                                 VkAccessFlags src_access, VkAccessFlags dst_access);

    VkContext& ctx_;
    const font::AtlasData& atlas_;

    VkCommandPool cmd_pool_ = VK_NULL_HANDLE;
    VkImage atlas_image_ = VK_NULL_HANDLE;
    VkDeviceMemory atlas_memory_ = VK_NULL_HANDLE;
    VkImageView atlas_view_ = VK_NULL_HANDLE;
    VkSampler atlas_sampler_ = VK_NULL_HANDLE;

    VkDescriptorSetLayout desc_layout_ = VK_NULL_HANDLE;
    VkDescriptorPool desc_pool_ = VK_NULL_HANDLE;
    VkPipelineLayout pipeline_layout_ = VK_NULL_HANDLE;

    VkPipeline pipe_slice_ = VK_NULL_HANDLE;
    VkPipeline pipe_line_ = VK_NULL_HANDLE;
    VkPipeline pipe_text_ = VK_NULL_HANDLE;
    VkFormat pipeline_format_ = VK_FORMAT_UNDEFINED;

    std::array<FrameResources, kMaxFramesInFlight> frames_{};
    std::uint32_t frame_index_ = 0;
    int last_submitted_slot_ = -1;
    std::int64_t last_present_duration_ns_ = 0;
    double last_acquire_duration_ms_ = 0.0;
    std::uint32_t backpressure_skip_vsyncs_ = 0u;
    bool skip_next_present_for_backpressure_ = false;
    bool frame_submitted_since_wait_ = false;
    const std::atomic<bool>* abort_detach_requested_ = nullptr;
    const std::atomic<bool>* abort_render_paused_ = nullptr;
    bool initialized_ = false;
    bool render_thread_name_verified_ = false;

    static constexpr std::uint32_t kStagingSlotCount = 3u;
    static constexpr std::uint32_t kNoStagingSlot = 0xFFFFFFFFu;

    mutable std::mutex upload_mutex_;
    mutable std::mutex staging_slot_mutex_;
    std::array<std::vector<std::uint8_t>, kStagingSlotCount> staging_buffers_{};
    std::array<std::size_t, kStagingSlotCount> staging_sizes_{};
    std::uint32_t active_staging_slot_ = kNoStagingSlot;
    std::uint32_t draining_staging_slot_ = kNoStagingSlot;
    std::uint32_t pending_staging_slot_ = kNoStagingSlot;
    std::atomic<bool> has_pending_viewport_{ false };
    std::atomic<std::int32_t> current_mode_{ 0 };
    bool has_last_uploaded_ = false;
    std::size_t last_uploaded_len_ = 0u;
    std::uint64_t last_uploaded_hash_ = 0u;
    std::int32_t last_uploaded_mode_ = -1;
    bool last_uploaded_flame_mode_ = false;
    std::chrono::steady_clock::time_point last_upload_log_time_{};
    bool has_logged_upload_ = false;
    bool last_logged_flame_mode_ = false;
};

} // namespace ptbf::vk

#endif // PTBUGFINDER_VK_RENDERER_HPP
