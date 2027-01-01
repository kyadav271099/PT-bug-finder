#include "vk_renderer.hpp"

#include "line.frag.spv.hpp"
#include "line.vert.spv.hpp"
#include "slice.frag.spv.hpp"
#include "slice.vert.spv.hpp"
#include "text.frag.spv.hpp"
#include "text.vert.spv.hpp"

#include <android/log.h>
#include <algorithm>
#include <cstring>
#include <pthread.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>

namespace ptbf::vk {

namespace {
constexpr const char* kTag = "PTBF_VKREND";
constexpr std::size_t kInitialRectBytes = 256u * 1024u;  // 8k rects
constexpr std::size_t kInitialLineBytes = 128u * 1024u;  // ~5.4k vertices
constexpr std::size_t kInitialGlyphBytes = 192u * 1024u; // ~4.9k glyphs
constexpr std::uint32_t kHeaderFlagFlamegraphOnly = 1u;

std::size_t grow_capacity(std::size_t needed, std::size_t current) noexcept {
    std::size_t cap = std::max<std::size_t>(current, 65536u);
    while (cap < needed) {
        cap = (cap * 3u) / 2u;
    }
    return cap;
}

inline bool is_flamegraph_packet(const proto::ViewportHeader& hdr) noexcept {
    return ((hdr.flags & kHeaderFlagFlamegraphOnly) != 0u) ||
           (hdr.track_count == 0u &&
            hdr.slice_count == 0u &&
            hdr.sched_count == 0u &&
            hdr.jank_count == 0u &&
            hdr.flame_count > 0u);
}

inline std::uint64_t fnv1a_header_and_sampled_payload_hash64(const void* data, std::size_t total_len) noexcept {
    constexpr std::uint64_t kFnvOffset = 14695981039346656037ULL;
    constexpr std::uint64_t kFnvPrime = 1099511628211ULL;
    constexpr std::size_t kHeaderSize = sizeof(proto::ViewportHeader);
    constexpr std::size_t kSampleTarget = 512u;
    constexpr std::size_t kTailBytes = 64u;

    const auto* bytes = static_cast<const std::uint8_t*>(data);
    std::uint64_t h = kFnvOffset;
    auto mix_byte = [&h](std::uint8_t b) noexcept {
        h ^= static_cast<std::uint64_t>(b);
        h *= kFnvPrime;
    };

    h ^= static_cast<std::uint64_t>(total_len);
    h *= kFnvPrime;

    const std::size_t hdr_len = std::min(total_len, kHeaderSize);
    for (std::size_t i = 0; i < hdr_len; ++i) {
        mix_byte(bytes[i]);
    }
    if (total_len <= kHeaderSize) {
        return h;
    }

    const std::size_t payload_len = total_len - kHeaderSize;
    const std::uint8_t* payload = bytes + kHeaderSize;
    if (payload_len <= kSampleTarget) {
        for (std::size_t i = 0; i < payload_len; ++i) {
            mix_byte(payload[i]);
        }
        return h;
    }

    const std::size_t stride = std::max<std::size_t>(1u, payload_len / kSampleTarget);
    for (std::size_t i = 0; i < payload_len; i += stride) {
        mix_byte(payload[i]);
    }
    const std::size_t tail_start = payload_len > kTailBytes ? (payload_len - kTailBytes) : 0u;
    for (std::size_t i = tail_start; i < payload_len; ++i) {
        mix_byte(payload[i]);
    }
    return h;
}
} // namespace

VkRenderer::VkRenderer(VkContext& ctx, const font::AtlasData& atlas)
    : ctx_(ctx), atlas_(atlas) {}

VkRenderer::~VkRenderer() noexcept {
    shutdown();
}

bool VkRenderer::init() {
    if (initialized_) {
        return true;
    }
    if (!ctx_.is_device_ready()) {
        return false;
    }
    if (!create_command_pool() ||
        !create_atlas_texture() ||
        !create_descriptor_layout_and_pool() ||
        !create_frame_resources() ||
        !create_pipeline_layout()) {
        shutdown();
        return false;
    }
    if (!create_graphics_pipelines()) {
        shutdown();
        return false;
    }
    initialized_ = true;
    render_thread_name_verified_ = false;
    // Re-apply in case the GPU driver altered thread comm during vkCreateGraphicsPipelines.
    name_current_render_thread();
    __android_log_print(
        ANDROID_LOG_INFO, kTag,
        "Vulkan renderer initialized (1-frame-in-flight SSBOs, <=3 draw calls/frame, 8ms acquire/fence guard, 4ms detach fence, 3.0ms/8ms adaptive BLAST pacer)"
    );
    return true;
}

void VkRenderer::name_current_render_thread() noexcept {
    (void)::prctl(PR_SET_NAME, "ptbf-vk-render", 0, 0, 0);
    (void)::pthread_setname_np(::pthread_self(), "ptbf-vk-render");
}

void VkRenderer::verify_and_log_render_thread_name(const char* phase) noexcept {
    char name_buf[32]{};
    (void)::prctl(PR_GET_NAME, name_buf, 0, 0, 0);
    if (std::strcmp(name_buf, "ptbf-vk-render") != 0) {
        name_current_render_thread();
        std::memset(name_buf, 0, sizeof(name_buf));
        (void)::prctl(PR_GET_NAME, name_buf, 0, 0, 0);
    }
    const int tid = static_cast<int>(::syscall(SYS_gettid));
    __android_log_print(
        ANDROID_LOG_INFO, kTag,
        "Render thread name='%s' tid=%d (%s)",
        name_buf,
        tid,
        phase != nullptr ? phase : "init"
    );
}

void VkRenderer::on_render_mode_switched(std::int32_t mode) noexcept {
    current_mode_.store(mode, std::memory_order_release);
    reset_backpressure_state();
    __android_log_print(
        ANDROID_LOG_INFO, kTag,
        "Seamless render mode switch -> %s (0 swapchain/pipeline/SSBO teardown)",
        mode == 1 ? "FLAMEGRAPH" : "TIMELINE"
    );
}

void VkRenderer::reset_backpressure_state() noexcept {
    last_present_duration_ns_ = 0;
    last_acquire_duration_ms_ = 0.0;
    backpressure_skip_vsyncs_ = 0u;
    skip_next_present_for_backpressure_ = false;
}

bool VkRenderer::rebuild_pipelines() {
    if (!initialized_) {
        return init();
    }
    ctx_.loader().vkDeviceWaitIdle(ctx_.device());
    destroy_pipelines();
    return create_graphics_pipelines();
}

bool VkRenderer::create_command_pool() {
    VkCommandPoolCreateInfo cpci{};
    cpci.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
    cpci.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    cpci.queueFamilyIndex = ctx_.graphics_queue_family();
    return ctx_.loader().vkCreateCommandPool(ctx_.device(), &cpci, nullptr, &cmd_pool_) == VK_SUCCESS;
}

bool VkRenderer::create_atlas_texture() {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();

    const VkImageUsageFlags base_usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    VkImageUsageFlags usage = base_usage;
    bool try_host_copy = false;
#if defined(VK_VERSION_1_4)
    if (ctx_.use_host_image_copy()) {
        usage |= VK_IMAGE_USAGE_HOST_TRANSFER_BIT;
        try_host_copy = true;
    }
#elif defined(VK_EXT_host_image_copy)
    if (ctx_.use_host_image_copy()) {
        usage |= VK_IMAGE_USAGE_HOST_TRANSFER_BIT_EXT;
        try_host_copy = true;
    }
#endif

    VkImageCreateInfo ici{};
    ici.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    ici.imageType = VK_IMAGE_TYPE_2D;
    ici.format = VK_FORMAT_R8_UNORM;
    ici.extent = { atlas_.width, atlas_.height, 1u };
    ici.mipLevels = 1;
    ici.arrayLayers = 1;
    ici.samples = VK_SAMPLE_COUNT_1_BIT;
    ici.tiling = VK_IMAGE_TILING_OPTIMAL;
    ici.usage = usage;
    ici.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ici.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;

    if (vk.vkCreateImage(dev, &ici, nullptr, &atlas_image_) != VK_SUCCESS) {
        if (!try_host_copy) {
            return false;
        }
        // Fallback if driver rejects HOST_TRANSFER_BIT on R8_UNORM.
        try_host_copy = false;
        ici.usage = base_usage;
        if (vk.vkCreateImage(dev, &ici, nullptr, &atlas_image_) != VK_SUCCESS) {
            return false;
        }
    }

    VkMemoryRequirements req{};
    vk.vkGetImageMemoryRequirements(dev, atlas_image_, &req);
    const std::uint32_t mem_idx = ctx_.find_memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (mem_idx == UINT32_MAX) {
        return false;
    }

    VkMemoryAllocateInfo mai{};
    mai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    mai.allocationSize = req.size;
    mai.memoryTypeIndex = mem_idx;
    if (vk.vkAllocateMemory(dev, &mai, nullptr, &atlas_memory_) != VK_SUCCESS) {
        return false;
    }
    if (vk.vkBindImageMemory(dev, atlas_image_, atlas_memory_, 0) != VK_SUCCESS) {
        return false;
    }

    bool uploaded = false;
    if (try_host_copy) {
        uploaded = upload_atlas_host_copy();
        if (uploaded) {
            __android_log_print(
                ANDROID_LOG_INFO, kTag,
                "Glyph atlas (%ux%u) uploaded via hostImageCopy (ext=%d)",
                atlas_.width, atlas_.height, ctx_.uses_host_image_copy_ext() ? 1 : 0
            );
        }
    }
    if (!uploaded) {
        if (!upload_atlas_staging()) {
            return false;
        }
        __android_log_print(
            ANDROID_LOG_INFO, kTag,
            "Glyph atlas (%ux%u) uploaded via staging buffer",
            atlas_.width, atlas_.height
        );
    }

    VkImageViewCreateInfo ivci{};
    ivci.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO;
    ivci.image = atlas_image_;
    ivci.viewType = VK_IMAGE_VIEW_TYPE_2D;
    ivci.format = VK_FORMAT_R8_UNORM;
    ivci.subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
    if (vk.vkCreateImageView(dev, &ivci, nullptr, &atlas_view_) != VK_SUCCESS) {
        return false;
    }

    VkSamplerCreateInfo sci{};
    sci.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO;
    sci.magFilter = VK_FILTER_LINEAR;
    sci.minFilter = VK_FILTER_LINEAR;
    sci.mipmapMode = VK_SAMPLER_MIPMAP_MODE_LINEAR;
    sci.addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    sci.addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    sci.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    sci.maxAnisotropy = 1.0f;
    return vk.vkCreateSampler(dev, &sci, nullptr, &atlas_sampler_) == VK_SUCCESS;
}

bool VkRenderer::upload_atlas_host_copy() {
#if defined(VK_VERSION_1_4) || defined(VK_EXT_host_image_copy)
    auto& vk = ctx_.loader();
    if (!vk.has_host_image_copy()) {
        return false;
    }
    VkDevice dev = ctx_.device();

#if defined(VK_VERSION_1_4)
    VkHostImageLayoutTransitionInfo tr{};
    tr.sType = VK_STRUCTURE_TYPE_HOST_IMAGE_LAYOUT_TRANSITION_INFO;
    VkMemoryToImageCopy region{};
    region.sType = VK_STRUCTURE_TYPE_MEMORY_TO_IMAGE_COPY;
    VkCopyMemoryToImageInfo copy{};
    copy.sType = VK_STRUCTURE_TYPE_COPY_MEMORY_TO_IMAGE_INFO;
#else
    VkHostImageLayoutTransitionInfoEXT tr{};
    tr.sType = VK_STRUCTURE_TYPE_HOST_IMAGE_LAYOUT_TRANSITION_INFO_EXT;
    VkMemoryToImageCopyEXT region{};
    region.sType = VK_STRUCTURE_TYPE_MEMORY_TO_IMAGE_COPY_EXT;
    VkCopyMemoryToImageInfoEXT copy{};
    copy.sType = VK_STRUCTURE_TYPE_COPY_MEMORY_TO_IMAGE_INFO_EXT;
#endif

    tr.image = atlas_image_;
    tr.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    tr.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    tr.subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
    if (vk.vkTransitionImageLayout(dev, 1, &tr) != VK_SUCCESS) {
        return false;
    }

    region.pHostPointer = atlas_.pixels.data();
    region.imageSubresource = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 };
    region.imageExtent = { atlas_.width, atlas_.height, 1u };

    copy.dstImage = atlas_image_;
    copy.dstImageLayout = VK_IMAGE_LAYOUT_GENERAL;
    copy.regionCount = 1;
    copy.pRegions = &region;
    if (vk.vkCopyMemoryToImage(dev, &copy) != VK_SUCCESS) {
        return false;
    }

    tr.oldLayout = VK_IMAGE_LAYOUT_GENERAL;
    tr.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    return vk.vkTransitionImageLayout(dev, 1, &tr) == VK_SUCCESS;
#else
    return false;
#endif
}

bool VkRenderer::upload_atlas_staging() {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    const VkDeviceSize byte_sz = atlas_.pixels.size();

    VkBuffer staging_buf = VK_NULL_HANDLE;
    VkDeviceMemory staging_mem = VK_NULL_HANDLE;

    VkBufferCreateInfo bci{};
    bci.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO;
    bci.size = byte_sz;
    bci.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    bci.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    if (vk.vkCreateBuffer(dev, &bci, nullptr, &staging_buf) != VK_SUCCESS) {
        return false;
    }

    VkMemoryRequirements req{};
    vk.vkGetBufferMemoryRequirements(dev, staging_buf, &req);
    const std::uint32_t mem_idx = ctx_.find_memory_type(
        req.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
    );
    if (mem_idx == UINT32_MAX) {
        vk.vkDestroyBuffer(dev, staging_buf, nullptr);
        return false;
    }

    VkMemoryAllocateInfo mai{};
    mai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    mai.allocationSize = req.size;
    mai.memoryTypeIndex = mem_idx;
    if (vk.vkAllocateMemory(dev, &mai, nullptr, &staging_mem) != VK_SUCCESS) {
        vk.vkDestroyBuffer(dev, staging_buf, nullptr);
        return false;
    }
    vk.vkBindBufferMemory(dev, staging_buf, staging_mem, 0);

    void* ptr = nullptr;
    if (vk.vkMapMemory(dev, staging_mem, 0, byte_sz, 0, &ptr) == VK_SUCCESS && ptr != nullptr) {
        std::memcpy(ptr, atlas_.pixels.data(), static_cast<std::size_t>(byte_sz));
        vk.vkUnmapMemory(dev, staging_mem);
    }

    VkCommandBufferAllocateInfo cbai{};
    cbai.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO;
    cbai.commandPool = cmd_pool_;
    cbai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cbai.commandBufferCount = 1;
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    if (vk.vkAllocateCommandBuffers(dev, &cbai, &cmd) != VK_SUCCESS) {
        vk.vkDestroyBuffer(dev, staging_buf, nullptr);
        vk.vkFreeMemory(dev, staging_mem, nullptr);
        return false;
    }

    VkCommandBufferBeginInfo cbbi{};
    cbbi.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
    cbbi.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    vk.vkBeginCommandBuffer(cmd, &cbbi);

    transition_image_layout(
        cmd, atlas_image_,
        VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
        0, VK_ACCESS_TRANSFER_WRITE_BIT
    );

    VkBufferImageCopy region{};
    region.imageSubresource = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 };
    region.imageExtent = { atlas_.width, atlas_.height, 1u };
    vk.vkCmdCopyBufferToImage(cmd, staging_buf, atlas_image_, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);

    transition_image_layout(
        cmd, atlas_image_,
        VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
        VK_ACCESS_TRANSFER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT
    );
    vk.vkEndCommandBuffer(cmd);

    VkSubmitInfo si{};
    si.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO;
    si.commandBufferCount = 1;
    si.pCommandBuffers = &cmd;
    vk.vkQueueSubmit(ctx_.graphics_queue(), 1, &si, VK_NULL_HANDLE);
    vk.vkQueueWaitIdle(ctx_.graphics_queue());

    vk.vkDestroyBuffer(dev, staging_buf, nullptr);
    vk.vkFreeMemory(dev, staging_mem, nullptr);
    return true;
}

bool VkRenderer::create_descriptor_layout_and_pool() {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();

    VkDescriptorSetLayoutBinding bindings[4]{};
    bindings[0] = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, nullptr };
    bindings[1] = { 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, nullptr };
    bindings[2] = { 2, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, nullptr };
    bindings[3] = { 3, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, nullptr };

    VkDescriptorSetLayoutCreateInfo dslci{};
    dslci.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO;
    dslci.bindingCount = 4;
    dslci.pBindings = bindings;
    if (vk.vkCreateDescriptorSetLayout(dev, &dslci, nullptr, &desc_layout_) != VK_SUCCESS) {
        return false;
    }

    VkDescriptorPoolSize pool_sizes[2]{};
    pool_sizes[0] = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 3u * kMaxFramesInFlight };
    pool_sizes[1] = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, kMaxFramesInFlight };

    VkDescriptorPoolCreateInfo dpci{};
    dpci.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO;
    dpci.maxSets = kMaxFramesInFlight;
    dpci.poolSizeCount = 2;
    dpci.pPoolSizes = pool_sizes;
    return vk.vkCreateDescriptorPool(dev, &dpci, nullptr, &desc_pool_) == VK_SUCCESS;
}

bool VkRenderer::ensure_ssbo_capacity(MappedSsbo& s, std::size_t needed_bytes, VkDescriptorSet ds, std::uint32_t binding) {
    if (s.buffer != VK_NULL_HANDLE && s.mapped != nullptr && s.capacity_bytes >= needed_bytes) {
        return true;
    }
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    const std::size_t new_cap = grow_capacity(needed_bytes, s.capacity_bytes);

    destroy_ssbo(s);

    VkBufferCreateInfo bci{};
    bci.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO;
    bci.size = new_cap;
    bci.usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
    bci.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    if (vk.vkCreateBuffer(dev, &bci, nullptr, &s.buffer) != VK_SUCCESS) {
        return false;
    }

    VkMemoryRequirements req{};
    vk.vkGetBufferMemoryRequirements(dev, s.buffer, &req);
    const std::uint32_t mem_idx = ctx_.find_memory_type(
        req.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
    );
    if (mem_idx == UINT32_MAX) {
        destroy_ssbo(s);
        return false;
    }

    VkMemoryAllocateInfo mai{};
    mai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    mai.allocationSize = req.size;
    mai.memoryTypeIndex = mem_idx;
    if (vk.vkAllocateMemory(dev, &mai, nullptr, &s.memory) != VK_SUCCESS) {
        destroy_ssbo(s);
        return false;
    }
    if (vk.vkBindBufferMemory(dev, s.buffer, s.memory, 0) != VK_SUCCESS) {
        destroy_ssbo(s);
        return false;
    }
    if (vk.vkMapMemory(dev, s.memory, 0, VK_WHOLE_SIZE, 0, &s.mapped) != VK_SUCCESS || s.mapped == nullptr) {
        destroy_ssbo(s);
        return false;
    }
    s.capacity_bytes = new_cap;

    VkDescriptorBufferInfo dbi{ s.buffer, 0, new_cap };
    VkWriteDescriptorSet wds{};
    wds.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;
    wds.dstSet = ds;
    wds.dstBinding = binding;
    wds.descriptorCount = 1;
    wds.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
    wds.pBufferInfo = &dbi;
    vk.vkUpdateDescriptorSets(dev, 1, &wds, 0, nullptr);
    return true;
}

void VkRenderer::destroy_ssbo(MappedSsbo& s) noexcept {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    if (dev == VK_NULL_HANDLE) {
        return;
    }
    if (s.mapped != nullptr && s.memory != VK_NULL_HANDLE) {
        vk.vkUnmapMemory(dev, s.memory);
        s.mapped = nullptr;
    }
    if (s.buffer != VK_NULL_HANDLE) {
        vk.vkDestroyBuffer(dev, s.buffer, nullptr);
        s.buffer = VK_NULL_HANDLE;
    }
    if (s.memory != VK_NULL_HANDLE) {
        vk.vkFreeMemory(dev, s.memory, nullptr);
        s.memory = VK_NULL_HANDLE;
    }
    s.capacity_bytes = 0;
}

bool VkRenderer::create_frame_resources() {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();

    VkCommandBufferAllocateInfo cbai{};
    cbai.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO;
    cbai.commandPool = cmd_pool_;
    cbai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cbai.commandBufferCount = kMaxFramesInFlight;
    VkCommandBuffer cmds[kMaxFramesInFlight]{};
    if (vk.vkAllocateCommandBuffers(dev, &cbai, cmds) != VK_SUCCESS) {
        return false;
    }

    VkDescriptorSetLayout layouts[kMaxFramesInFlight]{};
    for (std::uint32_t i = 0; i < kMaxFramesInFlight; ++i) {
        layouts[i] = desc_layout_;
    }
    VkDescriptorSetAllocateInfo dsai{};
    dsai.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO;
    dsai.descriptorPool = desc_pool_;
    dsai.descriptorSetCount = kMaxFramesInFlight;
    dsai.pSetLayouts = layouts;
    VkDescriptorSet sets[kMaxFramesInFlight]{};
    if (vk.vkAllocateDescriptorSets(dev, &dsai, sets) != VK_SUCCESS) {
        return false;
    }

    VkSemaphoreCreateInfo sci{};
    sci.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO;
    VkFenceCreateInfo fci{};
    fci.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO;
    fci.flags = VK_FENCE_CREATE_SIGNALED_BIT;

    for (std::uint32_t i = 0; i < kMaxFramesInFlight; ++i) {
        auto& fr = frames_[i];
        fr.cmd = cmds[i];
        fr.desc_set = sets[i];
        if (vk.vkCreateSemaphore(dev, &sci, nullptr, &fr.image_available) != VK_SUCCESS ||
            vk.vkCreateSemaphore(dev, &sci, nullptr, &fr.render_finished) != VK_SUCCESS ||
            vk.vkCreateFence(dev, &fci, nullptr, &fr.in_flight) != VK_SUCCESS) {
            return false;
        }
        if (!ensure_ssbo_capacity(fr.rect_ssbo, kInitialRectBytes, fr.desc_set, 0) ||
            !ensure_ssbo_capacity(fr.line_ssbo, kInitialLineBytes, fr.desc_set, 1) ||
            !ensure_ssbo_capacity(fr.glyph_ssbo, kInitialGlyphBytes, fr.desc_set, 2)) {
            return false;
        }
        VkDescriptorImageInfo dii{ atlas_sampler_, atlas_view_, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wds{};
        wds.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;
        wds.dstSet = fr.desc_set;
        wds.dstBinding = 3;
        wds.descriptorCount = 1;
        wds.descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
        wds.pImageInfo = &dii;
        vk.vkUpdateDescriptorSets(dev, 1, &wds, 0, nullptr);
    }
    ctx_.set_in_flight_fence(frames_[0].in_flight);
    ctx_.set_frame_submitted_since_wait(false);
    frame_submitted_since_wait_ = false;
    return true;
}

bool VkRenderer::create_pipeline_layout() {
    VkPushConstantRange pcr{};
    pcr.stageFlags = VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT;
    pcr.offset = 0;
    pcr.size = sizeof(PushConstants);

    VkPipelineLayoutCreateInfo plci{};
    plci.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO;
    plci.setLayoutCount = 1;
    plci.pSetLayouts = &desc_layout_;
    plci.pushConstantRangeCount = 1;
    plci.pPushConstantRanges = &pcr;
    return ctx_.loader().vkCreatePipelineLayout(ctx_.device(), &plci, nullptr, &pipeline_layout_) == VK_SUCCESS;
}

VkShaderModule VkRenderer::create_shader_module(const std::uint32_t* words, std::size_t word_count) {
    VkShaderModuleCreateInfo smci{};
    smci.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO;
    smci.codeSize = word_count * sizeof(std::uint32_t);
    smci.pCode = words;
    VkShaderModule mod = VK_NULL_HANDLE;
    if (ctx_.loader().vkCreateShaderModule(ctx_.device(), &smci, nullptr, &mod) != VK_SUCCESS) {
        return VK_NULL_HANDLE;
    }
    return mod;
}

bool VkRenderer::create_graphics_pipelines() {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    const VkFormat color_fmt = ctx_.swapchain_format();

    auto make_pipe = [&](const std::uint32_t* vs_words, std::size_t vs_cnt,
                         const std::uint32_t* fs_words, std::size_t fs_cnt,
                         VkPrimitiveTopology topo) -> VkPipeline {
        VkShaderModule vs = create_shader_module(vs_words, vs_cnt);
        VkShaderModule fs = create_shader_module(fs_words, fs_cnt);
        if (vs == VK_NULL_HANDLE || fs == VK_NULL_HANDLE) {
            if (vs != VK_NULL_HANDLE) vk.vkDestroyShaderModule(dev, vs, nullptr);
            if (fs != VK_NULL_HANDLE) vk.vkDestroyShaderModule(dev, fs, nullptr);
            return VK_NULL_HANDLE;
        }

        VkPipelineShaderStageCreateInfo stages[2]{};
        stages[0].sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        stages[0].stage = VK_SHADER_STAGE_VERTEX_BIT;
        stages[0].module = vs;
        stages[0].pName = "main";
        stages[1].sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
        stages[1].stage = VK_SHADER_STAGE_FRAGMENT_BIT;
        stages[1].module = fs;
        stages[1].pName = "main";

        VkPipelineVertexInputStateCreateInfo vi{};
        vi.sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO;

        VkPipelineInputAssemblyStateCreateInfo ia{};
        ia.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO;
        ia.topology = topo;

        VkPipelineViewportStateCreateInfo vp{};
        vp.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO;
        vp.viewportCount = 1;
        vp.scissorCount = 1;

        VkPipelineRasterizationStateCreateInfo rs{};
        rs.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO;
        rs.polygonMode = VK_POLYGON_MODE_FILL;
        rs.cullMode = VK_CULL_MODE_NONE;
        rs.frontFace = VK_FRONT_FACE_CLOCKWISE;
        rs.lineWidth = 1.0f;

        VkPipelineMultisampleStateCreateInfo ms{};
        ms.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO;
        ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;

        VkPipelineColorBlendAttachmentState cba{};
        cba.blendEnable = VK_TRUE;
        cba.srcColorBlendFactor = VK_BLEND_FACTOR_SRC_ALPHA;
        cba.dstColorBlendFactor = VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA;
        cba.colorBlendOp = VK_BLEND_OP_ADD;
        cba.srcAlphaBlendFactor = VK_BLEND_FACTOR_ONE;
        cba.dstAlphaBlendFactor = VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA;
        cba.alphaBlendOp = VK_BLEND_OP_ADD;
        cba.colorWriteMask = VK_COLOR_COMPONENT_R_BIT | VK_COLOR_COMPONENT_G_BIT |
                             VK_COLOR_COMPONENT_B_BIT | VK_COLOR_COMPONENT_A_BIT;

        VkPipelineColorBlendStateCreateInfo cb{};
        cb.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO;
        cb.attachmentCount = 1;
        cb.pAttachments = &cba;

        const VkDynamicState dyn_states[2] = { VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR };
        VkPipelineDynamicStateCreateInfo ds{};
        ds.sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO;
        ds.dynamicStateCount = 2;
        ds.pDynamicStates = dyn_states;

        VkGraphicsPipelineCreateInfo gpci{};
        gpci.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO;
        gpci.stageCount = 2;
        gpci.pStages = stages;
        gpci.pVertexInputState = &vi;
        gpci.pInputAssemblyState = &ia;
        gpci.pViewportState = &vp;
        gpci.pRasterizationState = &rs;
        gpci.pMultisampleState = &ms;
        gpci.pColorBlendState = &cb;
        gpci.pDynamicState = &ds;
        gpci.layout = pipeline_layout_;

        VkPipelineRenderingCreateInfo prci{};
        if (ctx_.use_dynamic_rendering()) {
            prci.sType = VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO;
            prci.colorAttachmentCount = 1;
            prci.pColorAttachmentFormats = &color_fmt;
            gpci.pNext = &prci;
            gpci.renderPass = VK_NULL_HANDLE;
        } else {
            gpci.renderPass = ctx_.render_pass();
            gpci.subpass = 0;
        }

        VkPipeline pipe = VK_NULL_HANDLE;
        if (vk.vkCreateGraphicsPipelines(dev, ctx_.pipeline_cache(), 1, &gpci, nullptr, &pipe) != VK_SUCCESS) {
            pipe = VK_NULL_HANDLE;
        }
        vk.vkDestroyShaderModule(dev, vs, nullptr);
        vk.vkDestroyShaderModule(dev, fs, nullptr);
        return pipe;
    };

    pipe_slice_ = make_pipe(
        ptbugfinder::shaders::kSLICE_VERT_SPV.data(), ptbugfinder::shaders::kSLICE_VERT_SPV.size(),
        ptbugfinder::shaders::kSLICE_FRAG_SPV.data(), ptbugfinder::shaders::kSLICE_FRAG_SPV.size(),
        VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST
    );
    pipe_line_ = make_pipe(
        ptbugfinder::shaders::kLINE_VERT_SPV.data(), ptbugfinder::shaders::kLINE_VERT_SPV.size(),
        ptbugfinder::shaders::kLINE_FRAG_SPV.data(), ptbugfinder::shaders::kLINE_FRAG_SPV.size(),
        VK_PRIMITIVE_TOPOLOGY_LINE_LIST
    );
    pipe_text_ = make_pipe(
        ptbugfinder::shaders::kTEXT_VERT_SPV.data(), ptbugfinder::shaders::kTEXT_VERT_SPV.size(),
        ptbugfinder::shaders::kTEXT_FRAG_SPV.data(), ptbugfinder::shaders::kTEXT_FRAG_SPV.size(),
        VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST
    );

    const bool ok = (pipe_slice_ != VK_NULL_HANDLE && pipe_line_ != VK_NULL_HANDLE && pipe_text_ != VK_NULL_HANDLE);
    if (ok) {
        pipeline_format_ = color_fmt;
    } else {
        __android_log_print(ANDROID_LOG_ERROR, kTag, "Failed to create graphics pipelines (format=%d)", static_cast<int>(color_fmt));
    }
    return ok;
}

void VkRenderer::destroy_pipelines() noexcept {
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    if (dev == VK_NULL_HANDLE) return;
    if (pipe_slice_ != VK_NULL_HANDLE) { vk.vkDestroyPipeline(dev, pipe_slice_, nullptr); pipe_slice_ = VK_NULL_HANDLE; }
    if (pipe_line_ != VK_NULL_HANDLE) { vk.vkDestroyPipeline(dev, pipe_line_, nullptr); pipe_line_ = VK_NULL_HANDLE; }
    if (pipe_text_ != VK_NULL_HANDLE) { vk.vkDestroyPipeline(dev, pipe_text_, nullptr); pipe_text_ = VK_NULL_HANDLE; }
    pipeline_format_ = VK_FORMAT_UNDEFINED;
}

void VkRenderer::transition_image_layout(
    VkCommandBuffer cmd, VkImage image, VkImageLayout old_l, VkImageLayout new_l,
    VkPipelineStageFlags src_stage, VkPipelineStageFlags dst_stage,
    VkAccessFlags src_access, VkAccessFlags dst_access
) {
    auto& vk = ctx_.loader();
    if (ctx_.use_sync2() && vk.vkCmdPipelineBarrier2 != nullptr) {
        VkImageMemoryBarrier2 b2{};
        b2.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2;
        b2.srcStageMask = src_stage;
        b2.srcAccessMask = src_access;
        b2.dstStageMask = dst_stage;
        b2.dstAccessMask = dst_access;
        b2.oldLayout = old_l;
        b2.newLayout = new_l;
        b2.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b2.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b2.image = image;
        b2.subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };

        VkDependencyInfo di{};
        di.sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO;
        di.imageMemoryBarrierCount = 1;
        di.pImageMemoryBarriers = &b2;
        vk.vkCmdPipelineBarrier2(cmd, &di);
        return;
    }

    VkImageMemoryBarrier imb{};
    imb.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER;
    imb.oldLayout = old_l;
    imb.newLayout = new_l;
    imb.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    imb.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    imb.image = image;
    imb.subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
    imb.srcAccessMask = src_access;
    imb.dstAccessMask = dst_access;
    vk.vkCmdPipelineBarrier(cmd, src_stage, dst_stage, 0, 0, nullptr, 0, nullptr, 1, &imb);
}

bool VkRenderer::render_frame(
    const timeline::FrameGeometry& geom,
    float time_sec,
    float density,
    std::uint64_t& out_gpu_duration_ns,
    std::uint32_t& out_draw_calls,
    bool& out_need_recreate_swapchain
) {
    return render_frame_ex(
        geom, time_sec, density,
        out_gpu_duration_ns, out_draw_calls, out_need_recreate_swapchain
    ) == FrameRenderStatus::Presented;
}

FrameRenderStatus VkRenderer::render_frame_ex(
    const timeline::FrameGeometry& geom,
    float time_sec,
    float density,
    std::uint64_t& out_gpu_duration_ns,
    std::uint32_t& out_draw_calls,
    bool& out_need_recreate_swapchain
) {
    out_gpu_duration_ns = 0;
    out_draw_calls = 0;
    out_need_recreate_swapchain = false;

    auto should_abort = [this]() noexcept -> bool {
        if (abort_detach_requested_ != nullptr &&
            abort_detach_requested_->load(std::memory_order_acquire)) {
            return true;
        }
        if (abort_render_paused_ != nullptr &&
            abort_render_paused_->load(std::memory_order_acquire)) {
            return true;
        }
        return !ctx_.is_surface_attached() || !ctx_.has_swapchain();
    };

    if (!initialized_ || should_abort()) {
        return FrameRenderStatus::Skipped;
    }
    const VkExtent2D extent = ctx_.swapchain_extent();
    if (extent.width == 0u || extent.height == 0u) {
        return FrameRenderStatus::Skipped;
    }

    // Adaptive BLAST backpressure guard: if the previous acquire exceeded 3.0 ms, timed out,
    // or vkQueuePresentKHR took > 8 ms, skip this vsync cleanly so SurfaceFlinger drains its
    // BLAST queue instead of piling up waitForBufferRelease / BufferStuffing stalls.
    if (consume_backpressure_skip_vsync()) {
        return FrameRenderStatus::Skipped;
    }

    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    auto& fr = frames_[frame_index_];

    // If detach_surface() already waited on the single in-flight fence, mirror that state
    // locally so we don't redundantly stall on the same fence.
    if (fr.fence_submitted && !ctx_.frame_submitted_since_wait()) {
        fr.fence_submitted = false;
        frame_submitted_since_wait_ = false;
    }

    // Strict 1-frame-in-flight BLAST pacing: wait cleanly on the single in-flight VkFence
    // (8 ms timeout) BEFORE vkAcquireNextImageKHR. If unsignaled, skip this vsync cleanly
    // and re-post for the next vsync instead of stalling inside acquire/waitForBufferRelease.
    if (fr.fence_submitted) {
        const VkResult wait_res = vk.vkWaitForFences(dev, 1, &fr.in_flight, VK_TRUE, kFenceTimeoutNs);
        if (wait_res == VK_TIMEOUT || wait_res == VK_NOT_READY) {
            backpressure_skip_vsyncs_ = std::max(backpressure_skip_vsyncs_, 1u);
            skip_next_present_for_backpressure_ = true;
            return FrameRenderStatus::TimedOut;
        }
        if (wait_res != VK_SUCCESS) {
            return FrameRenderStatus::Error;
        }
        fr.fence_submitted = false;
        frame_submitted_since_wait_ = false;
        ctx_.set_frame_submitted_since_wait(false);
    }

    // Collect GPU timestamp delta from the previous time this frame slot executed (non-blocking).
    if (fr.query_written && ctx_.timestamp_pool() != VK_NULL_HANDLE && vk.vkGetQueryPoolResults != nullptr) {
        std::uint64_t ts[2]{};
        const std::uint32_t q_base = frame_index_ * 2u;
        const VkResult qr = vk.vkGetQueryPoolResults(
            dev, ctx_.timestamp_pool(), q_base, 2, sizeof(ts), ts, sizeof(std::uint64_t), VK_QUERY_RESULT_64_BIT
        );
        if (qr == VK_SUCCESS && ts[1] >= ts[0]) {
            out_gpu_duration_ns = static_cast<std::uint64_t>(
                static_cast<double>(ts[1] - ts[0]) * static_cast<double>(ctx_.timestamp_period_ns())
            );
        }
        fr.query_written = false;
    }

    // Abort immediately before acquiring if detach or pause arrived while waiting on fence.
    if (should_abort()) {
        return FrameRenderStatus::Skipped;
    }

    // Short 8 ms timeout prevents dequeueBuffer / waitForBufferRelease from wedging ptbf-vk-render.
    std::uint32_t image_index = 0;
    const auto acq_t0 = std::chrono::steady_clock::now();
    const VkResult acq = vk.vkAcquireNextImageKHR(
        dev, ctx_.swapchain(), kAcquireTimeoutNs, fr.image_available, VK_NULL_HANDLE, &image_index
    );
    const auto acq_t1 = std::chrono::steady_clock::now();
    const double acquire_ms = static_cast<double>(
        std::chrono::duration_cast<std::chrono::nanoseconds>(acq_t1 - acq_t0).count()
    ) * 1e-6;
    last_acquire_duration_ms_ = acquire_ms;

    if (acq == VK_TIMEOUT || acq == VK_NOT_READY) {
        backpressure_skip_vsyncs_ = std::max(backpressure_skip_vsyncs_, 1u);
        skip_next_present_for_backpressure_ = true;
        return FrameRenderStatus::TimedOut;
    }
    if (acq == VK_ERROR_OUT_OF_DATE_KHR) {
        ctx_.mark_swapchain_suboptimal(true);
        out_need_recreate_swapchain = true;
        return FrameRenderStatus::SwapchainOutOfDate;
    }
    if (acq != VK_SUCCESS && acq != VK_SUBOPTIMAL_KHR) {
        return FrameRenderStatus::Error;
    }
    if (acquire_ms > kAcquireBackpressureThresholdMs) {
        // SurfaceFlinger took >3.0 ms to return a free buffer; skip the very next vsync so it drains.
        backpressure_skip_vsyncs_ = std::max(backpressure_skip_vsyncs_, 1u);
        skip_next_present_for_backpressure_ = true;
    }
    // Abort immediately after acquire if detaching/pausing: do NOT reset fence, upload SSBOs,
    // record commands, submit new GPU work, or present — let swapchain teardown reclaim the image.
    if (should_abort()) {
        return FrameRenderStatus::Skipped;
    }
    if (image_index >= ctx_.swapchain_images().size() || image_index >= ctx_.swapchain_image_views().size()) {
        return FrameRenderStatus::Error;
    }

    vk.vkResetFences(dev, 1, &fr.in_flight);

    // Zero-copy upload into persistently mapped HOST_VISIBLE | HOST_COHERENT SSBOs.
    const std::size_t rect_bytes = geom.rects.size() * sizeof(cull::GpuRectInstance);
    const std::size_t line_bytes = geom.lines.size() * sizeof(timeline::GpuLineVertex);
    const std::size_t glyph_bytes = geom.glyphs.size() * sizeof(timeline::GpuGlyphInstance);

    std::uint32_t safe_rect_count = 0u;
    std::uint32_t safe_line_count = 0u;
    std::uint32_t safe_glyph_count = 0u;

    if (rect_bytes > 0 && ensure_ssbo_capacity(fr.rect_ssbo, rect_bytes, fr.desc_set, 0)) {
        std::memcpy(fr.rect_ssbo.mapped, geom.rects.data(), rect_bytes);
        safe_rect_count = static_cast<std::uint32_t>(geom.rects.size());
    }
    if (line_bytes > 0 && ensure_ssbo_capacity(fr.line_ssbo, line_bytes, fr.desc_set, 1)) {
        std::memcpy(fr.line_ssbo.mapped, geom.lines.data(), line_bytes);
        safe_line_count = static_cast<std::uint32_t>(geom.lines.size());
    }
    if (glyph_bytes > 0 && ensure_ssbo_capacity(fr.glyph_ssbo, glyph_bytes, fr.desc_set, 2)) {
        std::memcpy(fr.glyph_ssbo.mapped, geom.glyphs.data(), glyph_bytes);
        safe_glyph_count = static_cast<std::uint32_t>(geom.glyphs.size());
    }

    vk.vkResetCommandBuffer(fr.cmd, 0);
    VkCommandBufferBeginInfo cbbi{};
    cbbi.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
    cbbi.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
    vk.vkBeginCommandBuffer(fr.cmd, &cbbi);

    const std::uint32_t q_base = frame_index_ * 2u;
    if (ctx_.timestamp_pool() != VK_NULL_HANDLE && vk.vkCmdResetQueryPool != nullptr) {
        vk.vkCmdResetQueryPool(fr.cmd, ctx_.timestamp_pool(), q_base, 2);
        vk.vkCmdWriteTimestamp(fr.cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, ctx_.timestamp_pool(), q_base);
    }

    // Clear to #0B1019 dark theme background so empty traces render cleanly with zero flicker.
    const VkClearValue clear_col{ { { 0.043f, 0.063f, 0.098f, 1.0f } } };

    if (ctx_.use_dynamic_rendering()) {
        transition_image_layout(
            fr.cmd, ctx_.swapchain_images()[image_index],
            VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
            0, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT
        );

        VkRenderingAttachmentInfo color_att{};
        color_att.sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO;
        color_att.imageView = ctx_.swapchain_image_views()[image_index];
        color_att.imageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
        color_att.loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR;
        color_att.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
        color_att.clearValue = clear_col;

        VkRenderingInfo ri{};
        ri.sType = VK_STRUCTURE_TYPE_RENDERING_INFO;
        ri.renderArea = { { 0, 0 }, extent };
        ri.layerCount = 1;
        ri.colorAttachmentCount = 1;
        ri.pColorAttachments = &color_att;
        vk.vkCmdBeginRendering(fr.cmd, &ri);
    } else {
        VkRenderPassBeginInfo rpbi{};
        rpbi.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO;
        rpbi.renderPass = ctx_.render_pass();
        rpbi.framebuffer = ctx_.framebuffers()[image_index];
        rpbi.renderArea = { { 0, 0 }, extent };
        rpbi.clearValueCount = 1;
        rpbi.pClearValues = &clear_col;
        vk.vkCmdBeginRenderPass(fr.cmd, &rpbi, VK_SUBPASS_CONTENTS_INLINE);
    }

    VkViewport vp{ 0.0f, 0.0f, static_cast<float>(extent.width), static_cast<float>(extent.height), 0.0f, 1.0f };
    VkRect2D sc{ { 0, 0 }, extent };
    vk.vkCmdSetViewport(fr.cmd, 0, 1, &vp);
    vk.vkCmdSetScissor(fr.cmd, 0, 1, &sc);

    float pre[4]{};
    ctx_.get_pretransform_matrix(pre);
    float log_w = 1.0f, log_h = 1.0f;
    ctx_.get_logical_extent(log_w, log_h);

    PushConstants pc{ log_w, log_h, pre[0], pre[1], pre[2], pre[3], time_sec, density };
    vk.vkCmdPushConstants(fr.cmd, pipeline_layout_, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof(pc), &pc);
    vk.vkCmdBindDescriptorSets(fr.cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline_layout_, 0, 1, &fr.desc_set, 0, nullptr);

    // Draw call 1: Instanced slices, flamegraph bars, sched, states, jank markers, gutter, ruler, accents.
    if (safe_rect_count > 0u && pipe_slice_ != VK_NULL_HANDLE) {
        vk.vkCmdBindPipeline(fr.cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe_slice_);
        vk.vkCmdDraw(fr.cmd, 6, safe_rect_count, 0, 0);
        ++out_draw_calls;
    }

    // Draw call 2: Grid ticks, track dividers, counter step lines, Bezier flows, gold/white selection border, guide hairline.
    if (safe_line_count > 0u && pipe_line_ != VK_NULL_HANDLE) {
        vk.vkCmdBindPipeline(fr.cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe_line_);
        vk.vkCmdDraw(fr.cmd, safe_line_count, 1, 0, 0);
        ++out_draw_calls;
    }

    // Draw call 3: SDF anti-aliased text glyphs (track names, ruler timestamps, slice/jank labels).
    if (safe_glyph_count > 0u && pipe_text_ != VK_NULL_HANDLE) {
        vk.vkCmdBindPipeline(fr.cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe_text_);
        vk.vkCmdDraw(fr.cmd, 6, safe_glyph_count, 0, 0);
        ++out_draw_calls;
    }

    if (ctx_.use_dynamic_rendering()) {
        vk.vkCmdEndRendering(fr.cmd);
        transition_image_layout(
            fr.cmd, ctx_.swapchain_images()[image_index],
            VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
            VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, 0
        );
    } else {
        vk.vkCmdEndRenderPass(fr.cmd);
    }

    if (ctx_.timestamp_pool() != VK_NULL_HANDLE && vk.vkCmdWriteTimestamp != nullptr) {
        vk.vkCmdWriteTimestamp(fr.cmd, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, ctx_.timestamp_pool(), q_base + 1u);
        fr.query_written = true;
    }

    vk.vkEndCommandBuffer(fr.cmd);

    const VkPipelineStageFlags wait_stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
    VkSubmitInfo si{};
    si.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO;
    si.waitSemaphoreCount = 1;
    si.pWaitSemaphores = &fr.image_available;
    si.pWaitDstStageMask = &wait_stage;
    si.commandBufferCount = 1;
    si.pCommandBuffers = &fr.cmd;
    si.signalSemaphoreCount = 1;
    si.pSignalSemaphores = &fr.render_finished;
    const VkResult sub_res = vk.vkQueueSubmit(ctx_.graphics_queue(), 1, &si, fr.in_flight);
    if (sub_res != VK_SUCCESS) {
        // Recreate fence so this frame slot cannot deadlock on an unsubmitted unsignaled fence.
        VkFence new_fence = VK_NULL_HANDLE;
        VkFenceCreateInfo fci{};
        fci.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO;
        fci.flags = VK_FENCE_CREATE_SIGNALED_BIT;
        if (vk.vkCreateFence(dev, &fci, nullptr, &new_fence) == VK_SUCCESS) {
            vk.vkDestroyFence(dev, fr.in_flight, nullptr);
            fr.in_flight = new_fence;
        }
        fr.fence_submitted = false;
        frame_submitted_since_wait_ = false;
        ctx_.set_in_flight_fence(fr.in_flight);
        ctx_.set_frame_submitted_since_wait(false);
        if (sub_res == VK_ERROR_OUT_OF_DATE_KHR) {
            ctx_.mark_swapchain_suboptimal(true);
            out_need_recreate_swapchain = true;
            return FrameRenderStatus::SwapchainOutOfDate;
        }
        return FrameRenderStatus::Error;
    }
    fr.fence_submitted = true;
    frame_submitted_since_wait_ = true;
    ctx_.set_frame_submitted_since_wait(true);
    last_submitted_slot_ = static_cast<int>(frame_index_);

    VkSwapchainKHR sc_handle = ctx_.swapchain();
    VkPresentInfoKHR pi{};
    pi.sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR;
    pi.waitSemaphoreCount = 1;
    pi.pWaitSemaphores = &fr.render_finished;
    pi.swapchainCount = 1;
    pi.pSwapchains = &sc_handle;
    pi.pImageIndices = &image_index;
    if (!render_thread_name_verified_) {
        render_thread_name_verified_ = true;
        verify_and_log_render_thread_name("vkQueuePresentKHR");
    }
    // Skip blocking vkQueuePresentKHR if detach/pause arrived while recording/submitting.
    // The single in-flight fence is already marked submitted, so detach_surface()'s bounded
    // 4 ms fence wait drains our <0.5 ms GPU pass cleanly without queueing a stalled present.
    if (should_abort()) {
        return FrameRenderStatus::Skipped;
    }
    const auto present_t0 = std::chrono::steady_clock::now();
    const VkResult pr = vk.vkQueuePresentKHR(ctx_.graphics_queue(), &pi);
    const auto present_t1 = std::chrono::steady_clock::now();
    last_present_duration_ns_ = std::chrono::duration_cast<std::chrono::nanoseconds>(present_t1 - present_t0).count();
    if (last_present_duration_ns_ > kPresentBackpressureThresholdNs) {
        backpressure_skip_vsyncs_ = std::max(backpressure_skip_vsyncs_, 1u);
        skip_next_present_for_backpressure_ = true;
    }
    if (pr == VK_ERROR_OUT_OF_DATE_KHR || pr == VK_SUBOPTIMAL_KHR) {
        ctx_.mark_swapchain_suboptimal(true);
        out_need_recreate_swapchain = true;
    }

    frame_index_ = (frame_index_ + 1u) % kMaxFramesInFlight;
    return FrameRenderStatus::Presented;
}

bool VkRenderer::submit_viewport_buffer(
    const void* data,
    std::size_t byte_len,
    timeline::TimelineController& /*controller*/
) {
    // Non-blocking try-swap: never stalls Android's main thread or ptbf-vk-render.
    std::unique_lock<std::mutex> lock(upload_mutex_, std::try_to_lock);
    if (!lock.owns_lock()) {
        return false;
    }

    auto log_reject = [data, byte_len](proto::ParseStatus status, const char* detail) {
        std::uint32_t magic = 0u;
        std::uint32_t ver = 0u;
        std::uint32_t total = 0u;
        if (data != nullptr && byte_len >= sizeof(proto::ViewportHeader)) {
            proto::ViewportHeader hdr{};
            std::memcpy(&hdr, data, sizeof(hdr));
            magic = hdr.magic;
            ver = hdr.version;
            total = hdr.total_bytes;
        }
        __android_log_print(
            ANDROID_LOG_WARN, kTag,
            "Viewport upload rejected: reason=%s detail=%s byte_len=%zu magic=0x%08x ver=%u total=%u",
            proto::parse_status_name(status),
            detail != nullptr ? detail : "unknown",
            byte_len,
            magic,
            ver,
            total
        );
    };

    proto::ViewportView pre_view{};
    proto::ParseStatus status = proto::ParseStatus::Ok;
    const char* detail = "ok";
    if (!proto::parse_viewport_buffer_ex(data, byte_len, pre_view, &status, &detail)) {
        log_reject(status, detail);
        return false;
    }

    const bool is_flame_buf = is_flamegraph_packet(pre_view.header);
    const std::int32_t effective_mode = is_flame_buf ? 1 : current_mode_.load(std::memory_order_acquire);
    const std::uint64_t packet_hash = fnv1a_header_and_sampled_payload_hash64(data, pre_view.size);
    if (has_last_uploaded_ &&
        pre_view.size == last_uploaded_len_ &&
        packet_hash == last_uploaded_hash_ &&
        effective_mode == last_uploaded_mode_ &&
        is_flame_buf == last_uploaded_flame_mode_) {
        return true;
    }

    // Pick a free staging slot guaranteed not owned by TimelineController or in-flight drain.
    std::uint32_t write_idx = kNoStagingSlot;
    {
        std::lock_guard<std::mutex> slot_lock(staging_slot_mutex_);
        for (std::uint32_t i = 0; i < kStagingSlotCount; ++i) {
            if (i != active_staging_slot_ && i != draining_staging_slot_ && i != pending_staging_slot_) {
                write_idx = i;
                break;
            }
        }
        if (write_idx == kNoStagingSlot && pending_staging_slot_ != kNoStagingSlot &&
            pending_staging_slot_ != active_staging_slot_ &&
            pending_staging_slot_ != draining_staging_slot_) {
            // Supersede unconsumed pending slot safely without blocking consumer or main thread.
            write_idx = pending_staging_slot_;
            pending_staging_slot_ = kNoStagingSlot;
            has_pending_viewport_.store(false, std::memory_order_release);
        }
    }
    if (write_idx == kNoStagingSlot) {
        return false;
    }

    auto& stage = staging_buffers_[write_idx];
    stage.resize(pre_view.size);
    std::memcpy(stage.data(), data, pre_view.size);
    staging_sizes_[write_idx] = pre_view.size;

    {
        std::lock_guard<std::mutex> slot_lock(staging_slot_mutex_);
        pending_staging_slot_ = write_idx;
        has_pending_viewport_.store(true, std::memory_order_release);
    }

    has_last_uploaded_ = true;
    last_uploaded_len_ = pre_view.size;
    last_uploaded_hash_ = packet_hash;
    last_uploaded_mode_ = effective_mode;
    last_uploaded_flame_mode_ = is_flame_buf;

    // Rate-limit info log strictly to: first upload, Timeline <-> Flamegraph mode switch,
    // or >= 3.0 seconds elapsed since previous upload log.
    const auto now = std::chrono::steady_clock::now();
    const bool mode_switched = has_logged_upload_ && (is_flame_buf != last_logged_flame_mode_);
    const bool interval_elapsed = has_logged_upload_ &&
        ((now - last_upload_log_time_) >= std::chrono::milliseconds(3000));

    if (!has_logged_upload_ || mode_switched || interval_elapsed) {
        has_logged_upload_ = true;
        last_upload_log_time_ = now;
        last_logged_flame_mode_ = is_flame_buf;
        __android_log_print(
            ANDROID_LOG_INFO, kTag,
            "Viewport staged: mode=%s tracks=%u totalTracks=%u slices=%u scheds=%u states=%u counters=%u janks=%u flows=%u flames=%u bytes=%zu",
            is_flame_buf ? "flamegraph" : "timeline",
            pre_view.header.track_count,
            pre_view.header.total_track_count,
            pre_view.header.slice_count,
            pre_view.header.sched_count,
            pre_view.header.state_count,
            pre_view.header.counter_count,
            pre_view.header.jank_count,
            pre_view.header.flow_count,
            pre_view.header.flame_count,
            pre_view.size
        );
    }
    return true;
}

bool VkRenderer::drain_pending_viewport_buffer(timeline::TimelineController& controller) {
    if (!has_pending_viewport_.load(std::memory_order_acquire)) {
        return false;
    }
    std::uint32_t slot = kNoStagingSlot;
    std::size_t byte_len = 0u;
    {
        std::lock_guard<std::mutex> slot_lock(staging_slot_mutex_);
        if (pending_staging_slot_ == kNoStagingSlot) {
            has_pending_viewport_.store(false, std::memory_order_release);
            return false;
        }
        slot = pending_staging_slot_;
        pending_staging_slot_ = kNoStagingSlot;
        draining_staging_slot_ = slot;
        byte_len = staging_sizes_[slot];
        has_pending_viewport_.store(false, std::memory_order_release);
    }

    proto::ParseStatus status = proto::ParseStatus::Ok;
    const char* detail = "ok";
    const bool ok = (byte_len > 0u && slot < kStagingSlotCount &&
                     controller.upload_viewport_buffer_checked(staging_buffers_[slot].data(), byte_len, &status, &detail));
    {
        std::lock_guard<std::mutex> slot_lock(staging_slot_mutex_);
        if (ok) {
            active_staging_slot_ = slot;
        }
        draining_staging_slot_ = kNoStagingSlot;
    }
    if (!ok) {
        __android_log_print(
            ANDROID_LOG_WARN, kTag,
            "Viewport drain rejected: reason=%s detail=%s bytes=%zu",
            proto::parse_status_name(status),
            detail != nullptr ? detail : "unknown",
            byte_len
        );
    }
    return ok;
}

void VkRenderer::trim_buffers() {
    {
        std::unique_lock<std::mutex> lock(upload_mutex_, std::try_to_lock);
        if (lock.owns_lock()) {
            std::uint32_t active = kNoStagingSlot;
            std::uint32_t draining = kNoStagingSlot;
            std::uint32_t pending = kNoStagingSlot;
            {
                std::lock_guard<std::mutex> slot_lock(staging_slot_mutex_);
                active = active_staging_slot_;
                draining = draining_staging_slot_;
                pending = pending_staging_slot_;
            }
            for (std::uint32_t i = 0; i < kStagingSlotCount; ++i) {
                if (i == active || i == draining || i == pending) {
                    continue;
                }
                auto& buf = staging_buffers_[i];
                if (buf.capacity() > proto::kMaxViewportBufferBytes) {
                    std::vector<std::uint8_t>().swap(buf);
                }
            }
        }
    }
    if (!initialized_) return;
    ctx_.loader().vkDeviceWaitIdle(ctx_.device());
    for (auto& fr : frames_) {
        if (fr.rect_ssbo.capacity_bytes > kInitialRectBytes * 2u) {
            destroy_ssbo(fr.rect_ssbo);
            ensure_ssbo_capacity(fr.rect_ssbo, kInitialRectBytes, fr.desc_set, 0);
        }
        if (fr.line_ssbo.capacity_bytes > kInitialLineBytes * 2u) {
            destroy_ssbo(fr.line_ssbo);
            ensure_ssbo_capacity(fr.line_ssbo, kInitialLineBytes, fr.desc_set, 1);
        }
        if (fr.glyph_ssbo.capacity_bytes > kInitialGlyphBytes * 2u) {
            destroy_ssbo(fr.glyph_ssbo);
            ensure_ssbo_capacity(fr.glyph_ssbo, kInitialGlyphBytes, fr.desc_set, 2);
        }
    }
}

void VkRenderer::shutdown() noexcept {
    if (!ctx_.is_device_ready()) {
        initialized_ = false;
        return;
    }
    auto& vk = ctx_.loader();
    VkDevice dev = ctx_.device();
    vk.vkDeviceWaitIdle(dev);

    destroy_pipelines();
    if (pipeline_layout_ != VK_NULL_HANDLE) {
        vk.vkDestroyPipelineLayout(dev, pipeline_layout_, nullptr);
        pipeline_layout_ = VK_NULL_HANDLE;
    }
    ctx_.set_in_flight_fence(VK_NULL_HANDLE);
    ctx_.set_frame_submitted_since_wait(false);
    frame_submitted_since_wait_ = false;
    for (auto& fr : frames_) {
        destroy_ssbo(fr.rect_ssbo);
        destroy_ssbo(fr.line_ssbo);
        destroy_ssbo(fr.glyph_ssbo);
        if (fr.image_available != VK_NULL_HANDLE) { vk.vkDestroySemaphore(dev, fr.image_available, nullptr); fr.image_available = VK_NULL_HANDLE; }
        if (fr.render_finished != VK_NULL_HANDLE) { vk.vkDestroySemaphore(dev, fr.render_finished, nullptr); fr.render_finished = VK_NULL_HANDLE; }
        if (fr.in_flight != VK_NULL_HANDLE) { vk.vkDestroyFence(dev, fr.in_flight, nullptr); fr.in_flight = VK_NULL_HANDLE; }
        fr.query_written = false;
        fr.fence_submitted = false;
    }
    if (desc_pool_ != VK_NULL_HANDLE) {
        vk.vkDestroyDescriptorPool(dev, desc_pool_, nullptr);
        desc_pool_ = VK_NULL_HANDLE;
    }
    if (desc_layout_ != VK_NULL_HANDLE) {
        vk.vkDestroyDescriptorSetLayout(dev, desc_layout_, nullptr);
        desc_layout_ = VK_NULL_HANDLE;
    }
    if (atlas_sampler_ != VK_NULL_HANDLE) { vk.vkDestroySampler(dev, atlas_sampler_, nullptr); atlas_sampler_ = VK_NULL_HANDLE; }
    if (atlas_view_ != VK_NULL_HANDLE) { vk.vkDestroyImageView(dev, atlas_view_, nullptr); atlas_view_ = VK_NULL_HANDLE; }
    if (atlas_image_ != VK_NULL_HANDLE) { vk.vkDestroyImage(dev, atlas_image_, nullptr); atlas_image_ = VK_NULL_HANDLE; }
    if (atlas_memory_ != VK_NULL_HANDLE) { vk.vkFreeMemory(dev, atlas_memory_, nullptr); atlas_memory_ = VK_NULL_HANDLE; }
    if (cmd_pool_ != VK_NULL_HANDLE) { vk.vkDestroyCommandPool(dev, cmd_pool_, nullptr); cmd_pool_ = VK_NULL_HANDLE; }
    initialized_ = false;
    render_thread_name_verified_ = false;
    last_submitted_slot_ = -1;
    has_last_uploaded_ = false;
    last_uploaded_len_ = 0u;
    last_uploaded_hash_ = 0u;
    last_uploaded_mode_ = -1;
    last_uploaded_flame_mode_ = false;
    reset_backpressure_state();
}

} // namespace ptbf::vk
