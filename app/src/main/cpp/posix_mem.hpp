#ifndef PTBUGFINDER_POSIX_MEM_HPP
#define PTBUGFINDER_POSIX_MEM_HPP

#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <sys/mman.h>
#include <unistd.h>

namespace ptbf::mem {

/// Returns the device's actual runtime memory page size via sysconf(_SC_PAGESIZE).
/// Never hardcodes 4096 or PAGE_SIZE so 16 KB (and future 64 KB) devices work seamlessly.
inline std::size_t runtime_page_size() noexcept {
    static const std::size_t kCachedPageSize = []() noexcept -> std::size_t {
        const long ps = ::sysconf(_SC_PAGESIZE);
        return (ps > 0) ? static_cast<std::size_t>(ps) : static_cast<std::size_t>(16384);
    }();
    return kCachedPageSize;
}

/// Returns total physical RAM in bytes reported by the kernel.
inline std::uint64_t total_physical_memory_bytes() noexcept {
    const long pages = ::sysconf(_SC_PHYS_PAGES);
    const std::size_t page_sz = runtime_page_size();
    if (pages <= 0) {
        return 0;
    }
    return static_cast<std::uint64_t>(pages) * static_cast<std::uint64_t>(page_sz);
}

/// Aligns `value` up to a multiple of `alignment` (must be power of two).
inline std::size_t align_up(std::size_t value, std::size_t alignment) noexcept {
    if (alignment == 0) {
        return value;
    }
    const std::size_t mask = alignment - 1;
    return (value + mask) & ~mask;
}

/// Aligns `value` up to the runtime system page size.
inline std::size_t align_up_page(std::size_t value) noexcept {
    return align_up(value, runtime_page_size());
}

/// Allocates a buffer aligned to at least the runtime page size using posix_memalign.
inline void* alloc_page_aligned(std::size_t bytes, std::size_t* out_allocated_bytes = nullptr) noexcept {
    const std::size_t page_sz = runtime_page_size();
    const std::size_t aligned_bytes = align_up(bytes == 0 ? page_sz : bytes, page_sz);
    void* ptr = nullptr;
    if (::posix_memalign(&ptr, page_sz, aligned_bytes) != 0) {
        return nullptr;
    }
    if (out_allocated_bytes != nullptr) {
        *out_allocated_bytes = aligned_bytes;
    }
    return ptr;
}

inline void free_page_aligned(void* ptr) noexcept {
    if (ptr != nullptr) {
        std::free(ptr);
    }
}

/// Releases physical backing pages for a page-aligned region back to the OS kernel.
inline void release_pages(void* ptr, std::size_t bytes) noexcept {
    if (ptr == nullptr || bytes == 0) {
        return;
    }
    const std::size_t page_sz = runtime_page_size();
    const auto addr = reinterpret_cast<std::uintptr_t>(ptr);
    const std::uintptr_t aligned_addr = (addr + (page_sz - 1)) & ~(page_sz - 1);
    if (aligned_addr >= addr + bytes) {
        return;
    }
    const std::size_t remaining = (addr + bytes) - aligned_addr;
    const std::size_t len = remaining & ~(page_sz - 1);
    if (len >= page_sz) {
        (void)::madvise(reinterpret_cast<void*>(aligned_addr), len, MADV_DONTNEED);
    }
}

} // namespace ptbf::mem

#endif // PTBUGFINDER_POSIX_MEM_HPP
