#ifndef PTBUGFINDER_VK_CONTEXT_HPP
#define PTBUGFINDER_VK_CONTEXT_HPP

#include "vk_loader.hpp"

#include <android/native_window.h>
#include <atomic>
#include <cstdint>
#include <string>
#include <vector>

namespace ptbf::vk {

/// Maximum time `detach_surface()` waits on the single in-flight VkFence before
/// falling back to `vkQueueWaitIdle(graphics_queue_)`. Avoids unconditional
/// `vkDeviceWaitIdle` stalls during surface teardown.
inline constexpr std::uint64_t kDetachFenceTimeoutNs = 4'000'000ULL;

/// Manages Vulkan Instance, Physical/Logical Device, Surface, Swapchain (honoring
/// `currentTransform` preTransform, `VK_PRESENT_MODE_FIFO_KHR`, and preferred 3 swapchain images),
/// persistent VkPipelineCache, dynamic rendering vs VkRenderPass fallback,
/// VK_EXT_host_image_copy / Vulkan 1.4 Host Image Copy, and GPU timestamp query pool.
/// Device and pipeline cache stay warm across surface detach/re-attach cycles.
class VkContext {
public:
    VkContext() = default;
    ~VkContext() noexcept;

    VkContext(const VkContext&) = delete;
    VkContext& operator=(const VkContext&) = delete;

    /// Initializes instance, device, queue, and persistent pipeline cache (once per session).
    bool init_device(const std::string& cache_dir);

    /// Creates/replaces Android surface & swapchain for `window`.
    bool attach_surface(ANativeWindow* window);

    /// Destroys ONLY swapchain, swapchain image views, fallback framebuffers/render pass,
    /// and surface. Keeps instance, device, queue, pipeline cache, and query pool alive.
    void detach_surface() noexcept;

    /// Race-free swapchain recreation on resize / rotation / App Bubble transform change.
    /// Skips immediately (zero `vkDeviceWaitIdle`) when extent and preTransform are unchanged
    /// and swapchain is healthy.
    bool recreate_swapchain(std::uint32_t hint_width, std::uint32_t hint_height);

    /// Persists VkPipelineCache to disk (`vk_pipeline_cache.bin`) at most ONCE per session
    /// asynchronously on `ptbf-vk-render` right after initial pipeline creation.
    void save_pipeline_cache() const;

    /// Shuts down all Vulkan handles cleanly (app exit / nativeDestroy only).
    void shutdown() noexcept;

    /// Finds a memory type matching `type_filter` and `properties`.
    std::uint32_t find_memory_type(std::uint32_t type_filter, VkMemoryPropertyFlags properties) const noexcept;

    /// Returns column-major 2x2 preTransform rotation matrix matching `current_transform_`.
    void get_pretransform_matrix(float out_mat2x2[4]) const noexcept;

    /// Logical viewport dimensions (pre-rotation).
    void get_logical_extent(float& out_w, float& out_h) const noexcept;

    // Accessors.
    VulkanLoader& loader() noexcept { return vk_; }
    const VulkanLoader& loader() const noexcept { return vk_; }

    VkInstance instance() const noexcept { return instance_; }
    VkPhysicalDevice physical_device() const noexcept { return physical_device_; }
    VkDevice device() const noexcept { return device_; }
    VkQueue graphics_queue() const noexcept { return graphics_queue_; }
    std::uint32_t graphics_queue_family() const noexcept { return graphics_queue_family_; }
    VkPipelineCache pipeline_cache() const noexcept { return pipeline_cache_; }

    VkSwapchainKHR swapchain() const noexcept { return swapchain_; }
    VkFormat swapchain_format() const noexcept { return swapchain_format_; }
    VkExtent2D swapchain_extent() const noexcept { return swapchain_extent_; }
    VkSurfaceTransformFlagBitsKHR current_transform() const noexcept { return current_transform_; }
    const std::vector<VkImage>& swapchain_images() const noexcept { return swapchain_images_; }
    const std::vector<VkImageView>& swapchain_image_views() const noexcept { return swapchain_image_views_; }
    const std::vector<VkFramebuffer>& framebuffers() const noexcept { return framebuffers_; }
    VkRenderPass render_pass() const noexcept { return render_pass_; }
    VkQueryPool timestamp_pool() const noexcept { return timestamp_pool_; }
    float timestamp_period_ns() const noexcept { return timestamp_period_ns_; }

    bool use_dynamic_rendering() const noexcept { return use_dynamic_rendering_; }
    bool use_sync2() const noexcept { return use_sync2_; }
    bool use_host_image_copy() const noexcept { return use_host_image_copy_; }
    bool uses_host_image_copy_ext() const noexcept { return used_hic_ext_; }
    std::uint32_t api_version() const noexcept { return negotiated_version_; }
    bool has_swapchain() const noexcept { return swapchain_ != VK_NULL_HANDLE; }
    bool is_surface_attached() const noexcept { return surface_attached_.load(std::memory_order_acquire); }
    bool is_device_ready() const noexcept { return device_ != VK_NULL_HANDLE; }
    void mark_swapchain_suboptimal(bool value = true) noexcept {
        swapchain_suboptimal_.store(value, std::memory_order_release);
    }
    bool is_swapchain_suboptimal() const noexcept {
        return swapchain_suboptimal_.load(std::memory_order_acquire);
    }

    /// Tracks the single in-flight frame fence (`MAX_FRAMES_IN_FLIGHT = 1`) so
    /// `detach_surface()` performs a bounded 4 ms wait instead of `vkDeviceWaitIdle`.
    void set_in_flight_fence(VkFence fence) noexcept { in_flight_fence_ = fence; }
    void set_frame_submitted_since_wait(bool submitted) noexcept {
        frame_submitted_since_wait_ = submitted;
    }
    bool frame_submitted_since_wait() const noexcept { return frame_submitted_since_wait_; }

private:
    bool create_swapchain_internal(
        std::uint32_t hint_width,
        std::uint32_t hint_height,
        const char* op_label,
        const VkSurfaceCapabilitiesKHR* pre_caps = nullptr
    );
    void destroy_swapchain_internal() noexcept;
    bool create_render_pass_fallback();
    bool create_framebuffers_fallback();
    void load_pipeline_cache();

    VulkanLoader vk_{};
    VkInstance instance_ = VK_NULL_HANDLE;
    VkPhysicalDevice physical_device_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    VkQueue graphics_queue_ = VK_NULL_HANDLE;
    std::uint32_t graphics_queue_family_ = 0;
    VkPhysicalDeviceMemoryProperties mem_props_{};
    VkPhysicalDeviceProperties dev_props_{};

    VkSurfaceKHR surface_ = VK_NULL_HANDLE;
    VkSwapchainKHR swapchain_ = VK_NULL_HANDLE;
    VkFormat swapchain_format_ = VK_FORMAT_B8G8R8A8_UNORM;
    VkColorSpaceKHR swapchain_color_space_ = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR;
    VkExtent2D swapchain_extent_{};
    VkSurfaceTransformFlagBitsKHR current_transform_ = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR;
    std::vector<VkImage> swapchain_images_;
    std::vector<VkImageView> swapchain_image_views_;

    // Classic Vulkan 1.1 fallback objects (created only when dynamic rendering unavailable).
    VkRenderPass render_pass_ = VK_NULL_HANDLE;
    std::vector<VkFramebuffer> framebuffers_;

    VkPipelineCache pipeline_cache_ = VK_NULL_HANDLE;
    std::string pipeline_cache_path_;

    VkQueryPool timestamp_pool_ = VK_NULL_HANDLE;
    float timestamp_period_ns_ = 0.0f;

    std::uint32_t negotiated_version_ = 0;
    std::uint32_t last_min_images_ = 0;
    std::uint32_t last_req_images_ = 0;
    std::uint32_t last_actual_images_ = 0;
    bool use_dynamic_rendering_ = false;
    bool use_sync2_ = false;
    bool use_host_image_copy_ = false;
    bool used_hic_ext_ = false;
    std::atomic<bool> surface_attached_{ false };
    std::atomic<bool> swapchain_suboptimal_{ false };
    mutable std::atomic<bool> pipeline_cache_saved_once_{ false };
    VkFence in_flight_fence_ = VK_NULL_HANDLE;
    bool frame_submitted_since_wait_ = false;
};

} // namespace ptbf::vk

#endif // PTBUGFINDER_VK_CONTEXT_HPP
