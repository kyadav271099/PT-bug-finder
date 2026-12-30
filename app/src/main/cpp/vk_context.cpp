#include "vk_context.hpp"

#include <android/log.h>
#include <algorithm>
#include <cstring>
#include <fstream>

namespace ptbf::vk {

namespace {
constexpr const char* kTag = "PTBF_VKCTX";
constexpr const char* kCacheFilename = "/vk_pipeline_cache.bin";

bool has_extension(const std::vector<VkExtensionProperties>& exts, const char* name) noexcept {
    for (const auto& e : exts) {
        if (std::strcmp(e.extensionName, name) == 0) {
            return true;
        }
    }
    return false;
}
} // namespace

VkContext::~VkContext() noexcept {
    shutdown();
}

bool VkContext::init_device(const std::string& cache_dir) {
    if (device_ != VK_NULL_HANDLE) {
        return true;
    }
    if (!vk_.load_library()) {
        return false;
    }

    negotiated_version_ = vk_.probe_version();
    if (negotiated_version_ < VK_API_VERSION_1_1) {
        __android_log_print(ANDROID_LOG_WARN, kTag, "Vulkan version 0x%x < 1.1; continuing with best effort", negotiated_version_);
    }

    pipeline_cache_path_ = cache_dir.empty() ? std::string{} : (cache_dir + kCacheFilename);

    VkApplicationInfo app_info{};
    app_info.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
    app_info.pApplicationName = "PT bug finder";
    app_info.applicationVersion = VK_MAKE_API_VERSION(0, 1, 0, 0);
    app_info.pEngineName = "ptbf_vulkan";
    app_info.engineVersion = VK_MAKE_API_VERSION(0, 1, 0, 0);
    app_info.apiVersion = negotiated_version_;

    const char* inst_exts[] = {
        VK_KHR_SURFACE_EXTENSION_NAME,
        VK_KHR_ANDROID_SURFACE_EXTENSION_NAME,
    };

    VkInstanceCreateInfo ici{};
    ici.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    ici.pApplicationInfo = &app_info;
    ici.enabledExtensionCount = 2;
    ici.ppEnabledExtensionNames = inst_exts;

    if (vk_.vkCreateInstance(&ici, nullptr, &instance_) != VK_SUCCESS) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "vkCreateInstance failed");
        return false;
    }
    if (!vk_.load_instance_procs(instance_)) {
        shutdown();
        return false;
    }

    std::uint32_t gpu_count = 0;
    vk_.vkEnumeratePhysicalDevices(instance_, &gpu_count, nullptr);
    if (gpu_count == 0) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "No Vulkan physical devices found");
        shutdown();
        return false;
    }
    std::vector<VkPhysicalDevice> gpus(gpu_count);
    vk_.vkEnumeratePhysicalDevices(instance_, &gpu_count, gpus.data());

    // Prefer discrete or integrated GPU with graphics queue.
    std::uint32_t chosen_qf = 0;
    bool found = false;
    for (VkPhysicalDevice gpu : gpus) {
        std::uint32_t qf_count = 0;
        vk_.vkGetPhysicalDeviceQueueFamilyProperties(gpu, &qf_count, nullptr);
        std::vector<VkQueueFamilyProperties> qfs(qf_count);
        vk_.vkGetPhysicalDeviceQueueFamilyProperties(gpu, &qf_count, qfs.data());
        for (std::uint32_t i = 0; i < qf_count; ++i) {
            if ((qfs[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) != 0u) {
                physical_device_ = gpu;
                chosen_qf = i;
                found = true;
                break;
            }
        }
        if (found) break;
    }
    if (!found) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "No graphics queue family found");
        shutdown();
        return false;
    }

    graphics_queue_family_ = chosen_qf;
    vk_.vkGetPhysicalDeviceProperties(physical_device_, &dev_props_);
    vk_.vkGetPhysicalDeviceMemoryProperties(physical_device_, &mem_props_);
    timestamp_period_ns_ = dev_props_.limits.timestampPeriod;

    // Query device extensions to negotiate dynamic rendering, sync2, and host image copy.
    std::uint32_t ext_count = 0;
    vk_.vkEnumerateDeviceExtensionProperties(physical_device_, nullptr, &ext_count, nullptr);
    std::vector<VkExtensionProperties> dev_exts(ext_count);
    vk_.vkEnumerateDeviceExtensionProperties(physical_device_, nullptr, &ext_count, dev_exts.data());

    std::vector<const char*> enabled_exts;
    enabled_exts.push_back(VK_KHR_SWAPCHAIN_EXTENSION_NAME);

    const std::uint32_t dev_ver = dev_props_.apiVersion;
    const std::uint32_t effective_ver = std::min(negotiated_version_, dev_ver);
    negotiated_version_ = effective_ver;

    bool enable_dyn_rendering = false;
    bool enable_sync2 = false;
    bool enable_hic = false;

    if (effective_ver >= VK_API_VERSION_1_3) {
        enable_dyn_rendering = true;
        enable_sync2 = true;
    } else {
        if (has_extension(dev_exts, "VK_KHR_dynamic_rendering")) {
            enabled_exts.push_back("VK_KHR_dynamic_rendering");
            enable_dyn_rendering = true;
        }
        if (has_extension(dev_exts, "VK_KHR_synchronization2")) {
            enabled_exts.push_back("VK_KHR_synchronization2");
            enable_sync2 = true;
        }
    }

    // Check Vulkan 1.4 or EXT host image copy availability via feature struct chain.
#if defined(VK_VERSION_1_4)
    VkPhysicalDeviceHostImageCopyFeatures hic_features{};
    hic_features.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_HOST_IMAGE_COPY_FEATURES;
    if (effective_ver >= VK_API_VERSION_1_4 && vk_.vkGetPhysicalDeviceFeatures2 != nullptr) {
        VkPhysicalDeviceFeatures2 f2{};
        f2.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
        f2.pNext = &hic_features;
        vk_.vkGetPhysicalDeviceFeatures2(physical_device_, &f2);
        if (hic_features.hostImageCopy == VK_TRUE) {
            enable_hic = true;
        }
    }
#endif

    // Build pNext feature enable chain.
    void* p_next = nullptr;
#if defined(VK_VERSION_1_3)
    VkPhysicalDeviceVulkan13Features vk13_enable{};
    if (effective_ver >= VK_API_VERSION_1_3) {
        vk13_enable.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES;
        vk13_enable.dynamicRendering = VK_TRUE;
        vk13_enable.synchronization2 = VK_TRUE;
        vk13_enable.pNext = p_next;
        p_next = &vk13_enable;
    }
#endif
#if defined(VK_KHR_dynamic_rendering)
    VkPhysicalDeviceDynamicRenderingFeaturesKHR dyn_khr_enable{};
    if (effective_ver < VK_API_VERSION_1_3 && enable_dyn_rendering) {
        dyn_khr_enable.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES_KHR;
        dyn_khr_enable.dynamicRendering = VK_TRUE;
        dyn_khr_enable.pNext = p_next;
        p_next = &dyn_khr_enable;
    }
#endif
#if defined(VK_VERSION_1_4)
    VkPhysicalDeviceHostImageCopyFeatures hic_enable{};
    if (enable_hic) {
        hic_enable.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_HOST_IMAGE_COPY_FEATURES;
        hic_enable.hostImageCopy = VK_TRUE;
        hic_enable.pNext = p_next;
        p_next = &hic_enable;
    }
#endif

    const float queue_priority = 1.0f;
    VkDeviceQueueCreateInfo qci{};
    qci.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO;
    qci.queueFamilyIndex = graphics_queue_family_;
    qci.queueCount = 1;
    qci.pQueuePriorities = &queue_priority;

    VkDeviceCreateInfo dci{};
    dci.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
    dci.pNext = p_next;
    dci.queueCreateInfoCount = 1;
    dci.pQueueCreateInfos = &qci;
    dci.enabledExtensionCount = static_cast<std::uint32_t>(enabled_exts.size());
    dci.ppEnabledExtensionNames = enabled_exts.data();

    if (vk_.vkCreateDevice(physical_device_, &dci, nullptr, &device_) != VK_SUCCESS) {
        // Retry with minimal Vulkan 1.1 features in case a driver rejects optional chains.
        enable_dyn_rendering = false;
        enable_sync2 = false;
        enable_hic = false;
        dci.pNext = nullptr;
        dci.enabledExtensionCount = 1;
        if (vk_.vkCreateDevice(physical_device_, &dci, nullptr, &device_) != VK_SUCCESS) {
            __android_log_print(ANDROID_LOG_ERROR, kTag, "vkCreateDevice failed");
            shutdown();
            return false;
        }
    }

    if (!vk_.load_device_procs(device_)) {
        shutdown();
        return false;
    }
    vk_.vkGetDeviceQueue(device_, graphics_queue_family_, 0, &graphics_queue_);

    use_dynamic_rendering_ = enable_dyn_rendering && vk_.has_dynamic_rendering();
    use_sync2_ = enable_sync2 && vk_.has_sync2();
    use_host_image_copy_ = enable_hic && vk_.has_host_image_copy();
    vk_.active_version = negotiated_version_;

    load_pipeline_cache();

    // Timestamp query pool for GPU frame duration reporting to ADPF.
    if (vk_.vkCreateQueryPool != nullptr && timestamp_period_ns_ > 0.0f) {
        VkQueryPoolCreateInfo qpci{};
        qpci.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO;
        qpci.queryType = VK_QUERY_TYPE_TIMESTAMP;
        qpci.queryCount = 8;
        if (vk_.vkCreateQueryPool(device_, &qpci, nullptr, &timestamp_pool_) != VK_SUCCESS) {
            timestamp_pool_ = VK_NULL_HANDLE;
        }
    }

    __android_log_print(
        ANDROID_LOG_INFO, kTag,
        "Vulkan %u.%u ready (%s) dynRender=%d sync2=%d hostImgCopy=%d",
        VK_API_VERSION_MAJOR(negotiated_version_),
        VK_API_VERSION_MINOR(negotiated_version_),
        dev_props_.deviceName,
        use_dynamic_rendering_ ? 1 : 0,
        use_sync2_ ? 1 : 0,
        use_host_image_copy_ ? 1 : 0
    );
    return true;
}

void VkContext::load_pipeline_cache() {
    std::vector<char> initial_data;
    if (!pipeline_cache_path_.empty()) {
        std::ifstream ifs(pipeline_cache_path_, std::ios::binary | std::ios::ate);
        if (ifs.is_open()) {
            const auto sz = ifs.tellg();
            if (sz > 0 && sz < (32 * 1024 * 1024)) {
                initial_data.resize(static_cast<std::size_t>(sz));
                ifs.seekg(0, std::ios::beg);
                ifs.read(initial_data.data(), sz);
            }
        }
    }
    VkPipelineCacheCreateInfo pcci{};
    pcci.sType = VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO;
    pcci.initialDataSize = initial_data.size();
    pcci.pInitialData = initial_data.empty() ? nullptr : initial_data.data();
    if (vk_.vkCreatePipelineCache(device_, &pcci, nullptr, &pipeline_cache_) != VK_SUCCESS) {
        pipeline_cache_ = VK_NULL_HANDLE;
    }
}

void VkContext::save_pipeline_cache() const {
    if (device_ == VK_NULL_HANDLE || pipeline_cache_ == VK_NULL_HANDLE || pipeline_cache_path_.empty()) {
        return;
    }
    std::size_t sz = 0;
    if (vk_.vkGetPipelineCacheData(device_, pipeline_cache_, &sz, nullptr) != VK_SUCCESS || sz == 0) {
        return;
    }
    std::vector<char> bytes(sz);
    if (vk_.vkGetPipelineCacheData(device_, pipeline_cache_, &sz, bytes.data()) != VK_SUCCESS) {
        return;
    }
    std::ofstream ofs(pipeline_cache_path_, std::ios::binary | std::ios::trunc);
    if (ofs.is_open()) {
        ofs.write(bytes.data(), static_cast<std::streamsize>(sz));
    }
}

bool VkContext::attach_surface(ANativeWindow* window) {
    if (window == nullptr || instance_ == VK_NULL_HANDLE || device_ == VK_NULL_HANDLE) {
        return false;
    }
    detach_surface();

    VkAndroidSurfaceCreateInfoKHR sci{};
    sci.sType = VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR;
    sci.window = window;
    if (vk_.vkCreateAndroidSurfaceKHR(instance_, &sci, nullptr, &surface_) != VK_SUCCESS) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "vkCreateAndroidSurfaceKHR failed");
        return false;
    }

    VkBool32 supported = VK_FALSE;
    vk_.vkGetPhysicalDeviceSurfaceSupportKHR(physical_device_, graphics_queue_family_, surface_, &supported);
    if (supported != VK_TRUE) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "Surface not supported by graphics queue");
        detach_surface();
        return false;
    }

    const auto w = static_cast<std::uint32_t>(std::max(1, ANativeWindow_getWidth(window)));
    const auto h = static_cast<std::uint32_t>(std::max(1, ANativeWindow_getHeight(window)));
    return create_swapchain_internal(w, h);
}

void VkContext::detach_surface() noexcept {
    if (device_ != VK_NULL_HANDLE && vk_.vkDeviceWaitIdle != nullptr) {
        vk_.vkDeviceWaitIdle(device_);
    }
    destroy_swapchain_internal();
    if (surface_ != VK_NULL_HANDLE && instance_ != VK_NULL_HANDLE && vk_.vkDestroySurfaceKHR != nullptr) {
        vk_.vkDestroySurfaceKHR(instance_, surface_, nullptr);
        surface_ = VK_NULL_HANDLE;
    }
}

bool VkContext::recreate_swapchain(std::uint32_t hint_width, std::uint32_t hint_height) {
    if (device_ == VK_NULL_HANDLE || surface_ == VK_NULL_HANDLE) {
        return false;
    }
    vk_.vkDeviceWaitIdle(device_);
    return create_swapchain_internal(hint_width, hint_height);
}

bool VkContext::create_swapchain_internal(std::uint32_t hint_width, std::uint32_t hint_height) {
    VkSurfaceCapabilitiesKHR caps{};
    if (vk_.vkGetPhysicalDeviceSurfaceCapabilitiesKHR(physical_device_, surface_, &caps) != VK_SUCCESS) {
        return false;
    }

    // Choose optimal surface format (prefer R8G8B8A8_UNORM / B8G8R8A8_UNORM).
    std::uint32_t fmt_count = 0;
    vk_.vkGetPhysicalDeviceSurfaceFormatsKHR(physical_device_, surface_, &fmt_count, nullptr);
    std::vector<VkSurfaceFormatKHR> formats(fmt_count);
    vk_.vkGetPhysicalDeviceSurfaceFormatsKHR(physical_device_, surface_, &fmt_count, formats.data());

    VkSurfaceFormatKHR chosen_fmt = formats.empty()
        ? VkSurfaceFormatKHR{ VK_FORMAT_R8G8B8A8_UNORM, VK_COLOR_SPACE_SRGB_NONLINEAR_KHR }
        : formats[0];
    for (const auto& f : formats) {
        if ((f.format == VK_FORMAT_R8G8B8A8_UNORM || f.format == VK_FORMAT_B8G8R8A8_UNORM) &&
            f.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR) {
            chosen_fmt = f;
            break;
        }
    }
    swapchain_format_ = chosen_fmt.format;
    swapchain_color_space_ = chosen_fmt.colorSpace;

    // Determine extent and honor currentTransform (swapchain preTransform).
    current_transform_ = caps.currentTransform;
    if (caps.currentExtent.width != UINT32_MAX && caps.currentExtent.height != UINT32_MAX) {
        swapchain_extent_ = caps.currentExtent;
    } else {
        swapchain_extent_.width = std::clamp(hint_width, caps.minImageExtent.width, caps.maxImageExtent.width);
        swapchain_extent_.height = std::clamp(hint_height, caps.minImageExtent.height, caps.maxImageExtent.height);
    }
    if (swapchain_extent_.width == 0 || swapchain_extent_.height == 0) {
        return false;
    }

    std::uint32_t img_count = std::max(3u, caps.minImageCount);
    if (caps.maxImageCount > 0 && img_count > caps.maxImageCount) {
        img_count = caps.maxImageCount;
    }

    VkCompositeAlphaFlagBitsKHR comp_alpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;
    if ((caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR) != 0u) {
        comp_alpha = VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
    }

    VkSwapchainKHR old_swapchain = swapchain_;

    VkSwapchainCreateInfoKHR ci{};
    ci.sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR;
    ci.surface = surface_;
    ci.minImageCount = img_count;
    ci.imageFormat = swapchain_format_;
    ci.imageColorSpace = swapchain_color_space_;
    ci.imageExtent = swapchain_extent_;
    ci.imageArrayLayers = 1;
    ci.imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    ci.imageSharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ci.preTransform = current_transform_;
    ci.compositeAlpha = comp_alpha;
    ci.presentMode = VK_PRESENT_MODE_FIFO_KHR; // VSync-paced; works on every Android GPU.
    ci.clipped = VK_TRUE;
    ci.oldSwapchain = old_swapchain;

    VkSwapchainKHR new_sc = VK_NULL_HANDLE;
    if (vk_.vkCreateSwapchainKHR(device_, &ci, nullptr, &new_sc) != VK_SUCCESS) {
        return false;
    }

    // Tear down old image views / framebuffers / swapchain cleanly after creating replacement.
    destroy_swapchain_internal();
    swapchain_ = new_sc;

    std::uint32_t actual_imgs = 0;
    vk_.vkGetSwapchainImagesKHR(device_, swapchain_, &actual_imgs, nullptr);
    swapchain_images_.resize(actual_imgs);
    vk_.vkGetSwapchainImagesKHR(device_, swapchain_, &actual_imgs, swapchain_images_.data());

    swapchain_image_views_.resize(actual_imgs, VK_NULL_HANDLE);
    for (std::uint32_t i = 0; i < actual_imgs; ++i) {
        VkImageViewCreateInfo ivci{};
        ivci.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO;
        ivci.image = swapchain_images_[i];
        ivci.viewType = VK_IMAGE_VIEW_TYPE_2D;
        ivci.format = swapchain_format_;
        ivci.subresourceRange.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        ivci.subresourceRange.baseMipLevel = 0;
        ivci.subresourceRange.levelCount = 1;
        ivci.subresourceRange.baseArrayLayer = 0;
        ivci.subresourceRange.layerCount = 1;
        if (vk_.vkCreateImageView(device_, &ivci, nullptr, &swapchain_image_views_[i]) != VK_SUCCESS) {
            return false;
        }
    }

    if (!use_dynamic_rendering_) {
        if (!create_render_pass_fallback() || !create_framebuffers_fallback()) {
            return false;
        }
    }
    return true;
}

void VkContext::destroy_swapchain_internal() noexcept {
    if (device_ == VK_NULL_HANDLE) {
        return;
    }
    for (VkFramebuffer fb : framebuffers_) {
        if (fb != VK_NULL_HANDLE) vk_.vkDestroyFramebuffer(device_, fb, nullptr);
    }
    framebuffers_.clear();
    if (render_pass_ != VK_NULL_HANDLE) {
        vk_.vkDestroyRenderPass(device_, render_pass_, nullptr);
        render_pass_ = VK_NULL_HANDLE;
    }
    for (VkImageView iv : swapchain_image_views_) {
        if (iv != VK_NULL_HANDLE) vk_.vkDestroyImageView(device_, iv, nullptr);
    }
    swapchain_image_views_.clear();
    swapchain_images_.clear();
    if (swapchain_ != VK_NULL_HANDLE) {
        vk_.vkDestroySwapchainKHR(device_, swapchain_, nullptr);
        swapchain_ = VK_NULL_HANDLE;
    }
}

bool VkContext::create_render_pass_fallback() {
    if (render_pass_ != VK_NULL_HANDLE) {
        vk_.vkDestroyRenderPass(device_, render_pass_, nullptr);
        render_pass_ = VK_NULL_HANDLE;
    }
    VkAttachmentDescription color_att{};
    color_att.format = swapchain_format_;
    color_att.samples = VK_SAMPLE_COUNT_1_BIT;
    color_att.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR;
    color_att.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
    color_att.stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE;
    color_att.stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE;
    color_att.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    color_att.finalLayout = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;

    VkAttachmentReference color_ref{};
    color_ref.attachment = 0;
    color_ref.layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;

    VkSubpassDescription subpass{};
    subpass.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS;
    subpass.colorAttachmentCount = 1;
    subpass.pColorAttachments = &color_ref;

    VkSubpassDependency dep{};
    dep.srcSubpass = VK_SUBPASS_EXTERNAL;
    dep.dstSubpass = 0;
    dep.srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
    dep.dstStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
    dep.srcAccessMask = 0;
    dep.dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;

    VkRenderPassCreateInfo rpci{};
    rpci.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO;
    rpci.attachmentCount = 1;
    rpci.pAttachments = &color_att;
    rpci.subpassCount = 1;
    rpci.pSubpasses = &subpass;
    rpci.dependencyCount = 1;
    rpci.pDependencies = &dep;

    return vk_.vkCreateRenderPass(device_, &rpci, nullptr, &render_pass_) == VK_SUCCESS;
}

bool VkContext::create_framebuffers_fallback() {
    framebuffers_.assign(swapchain_image_views_.size(), VK_NULL_HANDLE);
    for (std::size_t i = 0; i < swapchain_image_views_.size(); ++i) {
        VkImageView att = swapchain_image_views_[i];
        VkFramebufferCreateInfo fci{};
        fci.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO;
        fci.renderPass = render_pass_;
        fci.attachmentCount = 1;
        fci.pAttachments = &att;
        fci.width = swapchain_extent_.width;
        fci.height = swapchain_extent_.height;
        fci.layers = 1;
        if (vk_.vkCreateFramebuffer(device_, &fci, nullptr, &framebuffers_[i]) != VK_SUCCESS) {
            return false;
        }
    }
    return true;
}

std::uint32_t VkContext::find_memory_type(std::uint32_t type_filter, VkMemoryPropertyFlags properties) const noexcept {
    for (std::uint32_t i = 0; i < mem_props_.memoryTypeCount; ++i) {
        if ((type_filter & (1u << i)) != 0u &&
            (mem_props_.memoryTypes[i].propertyFlags & properties) == properties) {
            return i;
        }
    }
    return UINT32_MAX;
}

void VkContext::get_pretransform_matrix(float out_mat2x2[4]) const noexcept {
    // Column-major 2x2 matrix for GLSL: col0 = (m0, m1), col1 = (m2, m3).
    switch (current_transform_) {
        case VK_SURFACE_TRANSFORM_ROTATE_90_BIT_KHR:
            out_mat2x2[0] = 0.0f;  out_mat2x2[1] = 1.0f;
            out_mat2x2[2] = -1.0f; out_mat2x2[3] = 0.0f;
            break;
        case VK_SURFACE_TRANSFORM_ROTATE_180_BIT_KHR:
            out_mat2x2[0] = -1.0f; out_mat2x2[1] = 0.0f;
            out_mat2x2[2] = 0.0f;  out_mat2x2[3] = -1.0f;
            break;
        case VK_SURFACE_TRANSFORM_ROTATE_270_BIT_KHR:
            out_mat2x2[0] = 0.0f; out_mat2x2[1] = -1.0f;
            out_mat2x2[2] = 1.0f; out_mat2x2[3] = 0.0f;
            break;
        default: // IDENTITY
            out_mat2x2[0] = 1.0f; out_mat2x2[1] = 0.0f;
            out_mat2x2[2] = 0.0f; out_mat2x2[3] = 1.0f;
            break;
    }
}

void VkContext::get_logical_extent(float& out_w, float& out_h) const noexcept {
    if (current_transform_ == VK_SURFACE_TRANSFORM_ROTATE_90_BIT_KHR ||
        current_transform_ == VK_SURFACE_TRANSFORM_ROTATE_270_BIT_KHR) {
        out_w = static_cast<float>(swapchain_extent_.height);
        out_h = static_cast<float>(swapchain_extent_.width);
    } else {
        out_w = static_cast<float>(swapchain_extent_.width);
        out_h = static_cast<float>(swapchain_extent_.height);
    }
}

void VkContext::shutdown() noexcept {
    if (device_ != VK_NULL_HANDLE && vk_.vkDeviceWaitIdle != nullptr) {
        vk_.vkDeviceWaitIdle(device_);
    }
    save_pipeline_cache();
    detach_surface();
    if (timestamp_pool_ != VK_NULL_HANDLE && device_ != VK_NULL_HANDLE) {
        vk_.vkDestroyQueryPool(device_, timestamp_pool_, nullptr);
        timestamp_pool_ = VK_NULL_HANDLE;
    }
    if (pipeline_cache_ != VK_NULL_HANDLE && device_ != VK_NULL_HANDLE) {
        vk_.vkDestroyPipelineCache(device_, pipeline_cache_, nullptr);
        pipeline_cache_ = VK_NULL_HANDLE;
    }
    if (device_ != VK_NULL_HANDLE && vk_.vkDestroyDevice != nullptr) {
        vk_.vkDestroyDevice(device_, nullptr);
        device_ = VK_NULL_HANDLE;
    }
    if (instance_ != VK_NULL_HANDLE && vk_.vkDestroyInstance != nullptr) {
        vk_.vkDestroyInstance(instance_, nullptr);
        instance_ = VK_NULL_HANDLE;
    }
    vk_.unload();
    negotiated_version_ = 0;
}

} // namespace ptbf::vk
