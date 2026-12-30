#include "vk_loader.hpp"

#include <android/log.h>
#include <dlfcn.h>
#include <type_traits>

namespace ptbf::vk {

namespace {
constexpr const char* kTag = "PTBF_VKLOAD";

template <typename Fn>
Fn load_inst(PFN_vkGetInstanceProcAddr gipa, VkInstance instance, const char* name) noexcept {
    return reinterpret_cast<Fn>(gipa(instance, name));
}

template <typename Fn>
Fn load_dev(PFN_vkGetDeviceProcAddr gdpa, VkDevice device, const char* name) noexcept {
    return reinterpret_cast<Fn>(gdpa(device, name));
}
} // namespace

bool VulkanLoader::load_library() noexcept {
    if (lib_handle != nullptr && vkGetInstanceProcAddr != nullptr) {
        return true;
    }
    lib_handle = ::dlopen("libvulkan.so", RTLD_NOW | RTLD_LOCAL);
    if (lib_handle == nullptr) {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "dlopen(libvulkan.so) failed: %s", ::dlerror());
        return false;
    }
    vkGetInstanceProcAddr = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
        ::dlsym(lib_handle, "vkGetInstanceProcAddr")
    );
    if (vkGetInstanceProcAddr == nullptr) {
        unload();
        return false;
    }
    vkEnumerateInstanceVersion = load_inst<PFN_vkEnumerateInstanceVersion>(
        vkGetInstanceProcAddr, VK_NULL_HANDLE, "vkEnumerateInstanceVersion"
    );
    vkEnumerateInstanceExtensionProperties = load_inst<PFN_vkEnumerateInstanceExtensionProperties>(
        vkGetInstanceProcAddr, VK_NULL_HANDLE, "vkEnumerateInstanceExtensionProperties"
    );
    vkCreateInstance = load_inst<PFN_vkCreateInstance>(
        vkGetInstanceProcAddr, VK_NULL_HANDLE, "vkCreateInstance"
    );

    if (vkEnumerateInstanceVersion != nullptr) {
        std::uint32_t ver = VK_API_VERSION_1_0;
        if (vkEnumerateInstanceVersion(&ver) == VK_SUCCESS) {
            loader_version = ver;
        }
    } else {
        loader_version = VK_API_VERSION_1_0;
    }
    return vkCreateInstance != nullptr;
}

std::uint32_t VulkanLoader::probe_version() noexcept {
    if (!load_library()) {
        return 0;
    }
    if (loader_version >= VK_API_VERSION_1_4) return VK_API_VERSION_1_4;
    if (loader_version >= VK_API_VERSION_1_3) return VK_API_VERSION_1_3;
    if (loader_version >= VK_API_VERSION_1_1) return VK_API_VERSION_1_1;
    return loader_version;
}

bool VulkanLoader::load_instance_procs(VkInstance instance) noexcept {
    if (vkGetInstanceProcAddr == nullptr || instance == VK_NULL_HANDLE) {
        return false;
    }
    auto gi = [&](auto& fn, const char* name) noexcept {
        using FnType = std::remove_reference_t<decltype(fn)>;
        fn = load_inst<FnType>(vkGetInstanceProcAddr, instance, name);
    };
    gi(vkDestroyInstance, "vkDestroyInstance");
    gi(vkEnumeratePhysicalDevices, "vkEnumeratePhysicalDevices");
    gi(vkGetPhysicalDeviceProperties, "vkGetPhysicalDeviceProperties");
    gi(vkGetPhysicalDeviceFeatures, "vkGetPhysicalDeviceFeatures");
    gi(vkGetPhysicalDeviceFeatures2, "vkGetPhysicalDeviceFeatures2");
    gi(vkGetPhysicalDeviceMemoryProperties, "vkGetPhysicalDeviceMemoryProperties");
    gi(vkGetPhysicalDeviceQueueFamilyProperties, "vkGetPhysicalDeviceQueueFamilyProperties");
    gi(vkEnumerateDeviceExtensionProperties, "vkEnumerateDeviceExtensionProperties");
    gi(vkCreateDevice, "vkCreateDevice");
    gi(vkGetDeviceProcAddr, "vkGetDeviceProcAddr");
    gi(vkCreateAndroidSurfaceKHR, "vkCreateAndroidSurfaceKHR");
    gi(vkDestroySurfaceKHR, "vkDestroySurfaceKHR");
    gi(vkGetPhysicalDeviceSurfaceSupportKHR, "vkGetPhysicalDeviceSurfaceSupportKHR");
    gi(vkGetPhysicalDeviceSurfaceCapabilitiesKHR, "vkGetPhysicalDeviceSurfaceCapabilitiesKHR");
    gi(vkGetPhysicalDeviceSurfaceFormatsKHR, "vkGetPhysicalDeviceSurfaceFormatsKHR");
    gi(vkGetPhysicalDeviceSurfacePresentModesKHR, "vkGetPhysicalDeviceSurfacePresentModesKHR");

    return vkDestroyInstance && vkEnumeratePhysicalDevices && vkCreateDevice &&
           vkGetDeviceProcAddr && vkCreateAndroidSurfaceKHR && vkDestroySurfaceKHR;
}

bool VulkanLoader::load_device_procs(VkDevice device) noexcept {
    if (vkGetDeviceProcAddr == nullptr || device == VK_NULL_HANDLE) {
        return false;
    }
    auto gd = [&](auto& fn, const char* name) noexcept {
        using FnType = std::remove_reference_t<decltype(fn)>;
        fn = load_dev<FnType>(vkGetDeviceProcAddr, device, name);
    };

    gd(vkDestroyDevice, "vkDestroyDevice");
    gd(vkGetDeviceQueue, "vkGetDeviceQueue");
    gd(vkDeviceWaitIdle, "vkDeviceWaitIdle");
    gd(vkQueueSubmit, "vkQueueSubmit");
    gd(vkQueueWaitIdle, "vkQueueWaitIdle");
    gd(vkQueuePresentKHR, "vkQueuePresentKHR");

    gd(vkCreateSwapchainKHR, "vkCreateSwapchainKHR");
    gd(vkDestroySwapchainKHR, "vkDestroySwapchainKHR");
    gd(vkGetSwapchainImagesKHR, "vkGetSwapchainImagesKHR");
    gd(vkAcquireNextImageKHR, "vkAcquireNextImageKHR");

    gd(vkCreateImage, "vkCreateImage");
    gd(vkDestroyImage, "vkDestroyImage");
    gd(vkGetImageMemoryRequirements, "vkGetImageMemoryRequirements");
    gd(vkBindImageMemory, "vkBindImageMemory");
    gd(vkCreateImageView, "vkCreateImageView");
    gd(vkDestroyImageView, "vkDestroyImageView");
    gd(vkCreateSampler, "vkCreateSampler");
    gd(vkDestroySampler, "vkDestroySampler");

    gd(vkCreateBuffer, "vkCreateBuffer");
    gd(vkDestroyBuffer, "vkDestroyBuffer");
    gd(vkGetBufferMemoryRequirements, "vkGetBufferMemoryRequirements");
    gd(vkBindBufferMemory, "vkBindBufferMemory");
    gd(vkAllocateMemory, "vkAllocateMemory");
    gd(vkFreeMemory, "vkFreeMemory");
    gd(vkMapMemory, "vkMapMemory");
    gd(vkUnmapMemory, "vkUnmapMemory");

    gd(vkCreateCommandPool, "vkCreateCommandPool");
    gd(vkDestroyCommandPool, "vkDestroyCommandPool");
    gd(vkResetCommandPool, "vkResetCommandPool");
    gd(vkAllocateCommandBuffers, "vkAllocateCommandBuffers");
    gd(vkBeginCommandBuffer, "vkBeginCommandBuffer");
    gd(vkEndCommandBuffer, "vkEndCommandBuffer");
    gd(vkResetCommandBuffer, "vkResetCommandBuffer");

    gd(vkCreateFence, "vkCreateFence");
    gd(vkDestroyFence, "vkDestroyFence");
    gd(vkWaitForFences, "vkWaitForFences");
    gd(vkResetFences, "vkResetFences");
    gd(vkCreateSemaphore, "vkCreateSemaphore");
    gd(vkDestroySemaphore, "vkDestroySemaphore");

    gd(vkCreateQueryPool, "vkCreateQueryPool");
    gd(vkDestroyQueryPool, "vkDestroyQueryPool");
    gd(vkGetQueryPoolResults, "vkGetQueryPoolResults");

    gd(vkCreateDescriptorSetLayout, "vkCreateDescriptorSetLayout");
    gd(vkDestroyDescriptorSetLayout, "vkDestroyDescriptorSetLayout");
    gd(vkCreateDescriptorPool, "vkCreateDescriptorPool");
    gd(vkDestroyDescriptorPool, "vkDestroyDescriptorPool");
    gd(vkAllocateDescriptorSets, "vkAllocateDescriptorSets");
    gd(vkUpdateDescriptorSets, "vkUpdateDescriptorSets");

    gd(vkCreatePipelineLayout, "vkCreatePipelineLayout");
    gd(vkDestroyPipelineLayout, "vkDestroyPipelineLayout");
    gd(vkCreateShaderModule, "vkCreateShaderModule");
    gd(vkDestroyShaderModule, "vkDestroyShaderModule");
    gd(vkCreateGraphicsPipelines, "vkCreateGraphicsPipelines");
    gd(vkDestroyPipeline, "vkDestroyPipeline");
    gd(vkCreatePipelineCache, "vkCreatePipelineCache");
    gd(vkDestroyPipelineCache, "vkDestroyPipelineCache");
    gd(vkGetPipelineCacheData, "vkGetPipelineCacheData");

    gd(vkCreateRenderPass, "vkCreateRenderPass");
    gd(vkDestroyRenderPass, "vkDestroyRenderPass");
    gd(vkCreateFramebuffer, "vkCreateFramebuffer");
    gd(vkDestroyFramebuffer, "vkDestroyFramebuffer");
    gd(vkCmdBeginRenderPass, "vkCmdBeginRenderPass");
    gd(vkCmdEndRenderPass, "vkCmdEndRenderPass");

    gd(vkCmdBindPipeline, "vkCmdBindPipeline");
    gd(vkCmdBindDescriptorSets, "vkCmdBindDescriptorSets");
    gd(vkCmdPushConstants, "vkCmdPushConstants");
    gd(vkCmdSetViewport, "vkCmdSetViewport");
    gd(vkCmdSetScissor, "vkCmdSetScissor");
    gd(vkCmdDraw, "vkCmdDraw");
    gd(vkCmdPipelineBarrier, "vkCmdPipelineBarrier");
    gd(vkCmdCopyBufferToImage, "vkCmdCopyBufferToImage");
    gd(vkCmdResetQueryPool, "vkCmdResetQueryPool");
    gd(vkCmdWriteTimestamp, "vkCmdWriteTimestamp");

    // Dynamic rendering (Vulkan 1.3 core or VK_KHR_dynamic_rendering).
    gd(vkCmdBeginRendering, "vkCmdBeginRendering");
    if (!vkCmdBeginRendering) gd(vkCmdBeginRendering, "vkCmdBeginRenderingKHR");
    gd(vkCmdEndRendering, "vkCmdEndRendering");
    if (!vkCmdEndRendering) gd(vkCmdEndRendering, "vkCmdEndRenderingKHR");

    // Synchronization2 (Vulkan 1.3 core or VK_KHR_synchronization2).
    gd(vkCmdPipelineBarrier2, "vkCmdPipelineBarrier2");
    if (!vkCmdPipelineBarrier2) gd(vkCmdPipelineBarrier2, "vkCmdPipelineBarrier2KHR");

    // Host Image Copy (Vulkan 1.4 core or VK_EXT_host_image_copy).
#if defined(VK_VERSION_1_4) || defined(VK_EXT_host_image_copy)
    gd(vkCopyMemoryToImage, "vkCopyMemoryToImage");
    if (!vkCopyMemoryToImage) gd(vkCopyMemoryToImage, "vkCopyMemoryToImageEXT");
    gd(vkTransitionImageLayout, "vkTransitionImageLayout");
    if (!vkTransitionImageLayout) gd(vkTransitionImageLayout, "vkTransitionImageLayoutEXT");
#endif

    return vkDestroyDevice && vkGetDeviceQueue && vkQueueSubmit && vkCreateSwapchainKHR &&
           vkAcquireNextImageKHR && vkQueuePresentKHR && vkCreateGraphicsPipelines;
}

void VulkanLoader::unload() noexcept {
    if (lib_handle != nullptr) {
        ::dlclose(lib_handle);
        lib_handle = nullptr;
    }
    vkGetInstanceProcAddr = nullptr;
}

} // namespace ptbf::vk
