use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::OnceLock;

use ahash::AHashMap;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Minimum plausible positive trace timestamp (1 ms) used to ignore stray `ts == 0` / epoch stubs.
pub const MIN_VALID_TRACE_TS_NS: i64 = 1_000_000;

/// Maximum slice lookback window (10 s) used for B-Tree viewport queries and duration sanity checks.
pub const MAX_SLICE_LOOKBACK_CAP_NS: i64 = 10_000_000_000;

/// Thread-name source priority order (higher value wins; never downgraded by lower source).
pub const THREAD_NAME_PRIO_TID_FALLBACK: u8 = 0;
pub const THREAD_NAME_PRIO_MAIN_FALLBACK: u8 = 1;
pub const THREAD_NAME_PRIO_WAKING: u8 = 2;
pub const THREAD_NAME_PRIO_SCHED_SWITCH: u8 = 3;
pub const THREAD_NAME_PRIO_PROC_TREE: u8 = 4;
pub const THREAD_NAME_PRIO_TRACK_DESC: u8 = 5;

static RAYON_POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();

/// Releases freed heap arenas back to the OS without risking crashes across Android 9–17
/// (Scudo/jemalloc `M_PURGE` resolved dynamically via `dlsym` on Android Bionic;
/// guarded `dlsym("malloc_trim")` on non-Android Linux hosts; safe no-op elsewhere).
pub fn release_allocator_memory() {
    #[cfg(target_os = "android")]
    {
        use std::sync::OnceLock;
        type MalloptFn = unsafe extern "C" fn(libc::c_int, libc::c_int) -> libc::c_int;
        // Android Bionic M_PURGE = -101 (Scudo/jemalloc); returns 0 on success or -1 if unsupported.
        const M_PURGE: libc::c_int = -101;
        static MALLOPT_FN: OnceLock<Option<MalloptFn>> = OnceLock::new();

        let mallopt_opt = *MALLOPT_FN.get_or_init(|| {
            // SAFETY: `RTLD_DEFAULT` is valid on Android Bionic and `"mallopt\0"` is NUL-terminated.
            let sym = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    b"mallopt\0".as_ptr().cast::<libc::c_char>(),
                )
            };
            if sym.is_null() {
                None
            } else {
                // SAFETY: Bionic `libc.so` exports `int mallopt(int param, int value)`.
                Some(unsafe { std::mem::transmute::<*mut libc::c_void, MalloptFn>(sym) })
            }
        });

        if let Some(mallopt_fn) = mallopt_opt {
            // SAFETY: `mallopt_fn` was verified non-null from `dlsym`; `M_PURGE` with value `0`
            // asks Scudo/jemalloc to release unused pages back to the OS.
            let _ = unsafe { mallopt_fn(M_PURGE, 0) };
        }
    }
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        use std::sync::OnceLock;
        type MallocTrimFn = unsafe extern "C" fn(libc::size_t) -> libc::c_int;
        static MALLOC_TRIM_FN: OnceLock<Option<MallocTrimFn>> = OnceLock::new();

        let trim_opt = *MALLOC_TRIM_FN.get_or_init(|| {
            // SAFETY: `RTLD_DEFAULT` is valid on Linux glibc and `"malloc_trim\0"` is NUL-terminated.
            let sym = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    b"malloc_trim\0".as_ptr().cast::<libc::c_char>(),
                )
            };
            if sym.is_null() {
                None
            } else {
                // SAFETY: glibc exports `int malloc_trim(size_t pad)`.
                Some(unsafe { std::mem::transmute::<*mut libc::c_void, MallocTrimFn>(sym) })
            }
        });

        if let Some(trim_fn) = trim_opt {
            // SAFETY: `trim_fn` was verified non-null from `dlsym`; `pad = 0` trims free top pages.
            let _ = unsafe { trim_fn(0) };
        }
    }
}

/// Convenience alias for `release_allocator_memory()` used when closing traces or flushing staging buffers.
#[inline]
pub fn purge_allocator_pages() {
    release_allocator_memory();
}

/// Perfetto Android 14–17 `FrameTimelineEvent.JankType` bit flags.
pub const JANK_TYPE_NONE: i32 = 0x0001;
pub const JANK_TYPE_SF_SCHEDULING: i32 = 0x0002;
pub const JANK_TYPE_PREDICTION_ERROR: i32 = 0x0004;
pub const JANK_TYPE_DISPLAY_HAL: i32 = 0x0008;
pub const JANK_TYPE_SF_CPU_DEADLINE_MISSED: i32 = 0x0010;
pub const JANK_TYPE_SF_GPU_DEADLINE_MISSED: i32 = 0x0020;
pub const JANK_TYPE_APP_DEADLINE_MISSED: i32 = 0x0040;
pub const JANK_TYPE_BUFFER_STUFFING: i32 = 0x0080;
pub const JANK_TYPE_UNKNOWN_JANK: i32 = 0x0100;
pub const JANK_TYPE_SF_STUFFING: i32 = 0x0200;
pub const JANK_TYPE_FRAME_DROPPED: i32 = 0x0400;
pub const JANK_TYPE_NON_ANIMATING: i32 = 0x0800;
pub const JANK_TYPE_APP_RESYNCED: i32 = 0x1000;
/// Bitmask covering `None (0x0001)` and `NonAnimating (0x0800)`.
pub const JANK_TYPE_NON_ANIMATING_OR_NONE_MASK: i32 = JANK_TYPE_NONE | JANK_TYPE_NON_ANIMATING;

/// Returns true when `mask` contains `NonAnimating` (`0x0800`) and no real jank bits (`(mask & !0x0801) == 0`).
#[inline]
pub fn is_non_animating_only(mask: i32) -> bool {
    mask == JANK_TYPE_NON_ANIMATING
        || ((mask & JANK_TYPE_NON_ANIMATING) != 0
            && (mask & !JANK_TYPE_NON_ANIMATING_OR_NONE_MASK) == 0)
}

/// Returns true when `mask` sets at least one real jank flag outside `None | NonAnimating` (`0x0801`).
#[inline]
pub fn is_real_jank_type(mask: i32) -> bool {
    (mask & !JANK_TYPE_NON_ANIMATING_OR_NONE_MASK) != 0
}

/// Returns true only when a `frame_timeline` event represents real user-visible jank.
/// `Unspecified (0)`, `JANK_NONE (0x1)`, and `NonAnimating (0x800)` are NOT jank unless
/// `present_type == "DROPPED"` or `present_type == "LATE"` with `dur_ns > 16_666_667`.
#[inline]
pub fn is_effective_frame_jank(jank_type: i32, present_type: &str, dur_ns: i64) -> bool {
    if is_real_jank_type(jank_type) {
        return true;
    }
    if is_non_animating_only(jank_type) {
        return false;
    }
    present_type == "DROPPED" || (present_type == "LATE" && dur_ns > 16_666_667)
}

/// Decodes a Perfetto Android 14–17 `JankType` bitmask into a canonical `|`-joined label string.
/// Strips `JANK_NONE (0x0001)` and `NonAnimating (0x0800)` when formatting real jank flags.
pub fn decode_jank_type_label(mask: i32) -> String {
    if mask == 0 {
        return String::from("Unspecified");
    }
    if mask == JANK_TYPE_NONE {
        return String::from("None");
    }
    if is_non_animating_only(mask) {
        return String::from("NonAnimating");
    }
    let bits = mask & !JANK_TYPE_NON_ANIMATING_OR_NONE_MASK;
    let mut flags = Vec::with_capacity(4);
    if (bits & JANK_TYPE_SF_SCHEDULING) != 0 {
        flags.push("SfScheduling");
    }
    if (bits & JANK_TYPE_PREDICTION_ERROR) != 0 {
        flags.push("PredictionError");
    }
    if (bits & JANK_TYPE_DISPLAY_HAL) != 0 {
        flags.push("DisplayHal");
    }
    if (bits & JANK_TYPE_SF_CPU_DEADLINE_MISSED) != 0 {
        flags.push("SfCpuDeadlineMissed");
    }
    if (bits & JANK_TYPE_SF_GPU_DEADLINE_MISSED) != 0 {
        flags.push("SfGpuDeadlineMissed");
    }
    if (bits & JANK_TYPE_APP_DEADLINE_MISSED) != 0 {
        flags.push("AppDeadlineMissed");
    }
    if (bits & JANK_TYPE_BUFFER_STUFFING) != 0 {
        flags.push("BufferStuffing");
    }
    if (bits & JANK_TYPE_UNKNOWN_JANK) != 0 {
        flags.push("UnknownJank");
    }
    if (bits & JANK_TYPE_SF_STUFFING) != 0 {
        flags.push("SfStuffing");
    }
    if (bits & JANK_TYPE_APP_RESYNCED) != 0 {
        flags.push("AppResynced");
    }
    if (bits & JANK_TYPE_FRAME_DROPPED) != 0 {
        flags.push("FrameDropped");
    }
    if flags.is_empty() {
        format!("Jank(0x{mask:x})")
    } else {
        flags.join("|")
    }
}

/// Lowers the calling thread's scheduling priority (nice +10) on Android/Linux so
/// background parsing, scanning, and AI workers never starve Android's UI/main thread.
pub fn set_background_thread_priority() {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    // SAFETY: On Android/Linux NPTL, `PRIO_PROCESS` with `who = 0` sets nice value for the calling thread.
    unsafe {
        let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

/// Returns the single shared bounded 2-thread Rayon pool (`ptbf-work-*`, nice +10).
/// Never calls `available_parallelism()` so Android 17 never hits `/sys/fs/cgroup` SELinux denials.
pub fn shared_rayon_pool() -> Option<&'static rayon::ThreadPool> {
    RAYON_POOL
        .get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .thread_name(|i| format!("ptbf-work-{i}"))
                .start_handler(|_| set_background_thread_priority())
                .build()
                .ok()
        })
        .as_ref()
}

/// Ensures the shared bounded 2-thread Rayon pool is initialized.
pub fn init_rayon_pool() {
    let _ = shared_rayon_pool();
}

/// Formats large integer counts compactly (e.g., `3142000` -> `"3.1M"`, `12400` -> `"12.4K"`).
pub fn format_compact_count(n: i64) -> String {
    let abs = n.unsigned_abs();
    if abs >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if abs >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Formats a trace-relative timestamp compactly (e.g., `"+223.38s"`).
pub fn format_compact_rel_time(ts_ns: i64, base_ts_ns: i64) -> String {
    if ts_ns <= 0 {
        return String::from("+0.00s");
    }
    let delta_s = ts_ns.saturating_sub(base_ts_ns).max(0) as f64 / 1_000_000_000.0;
    format!("+{delta_s:.2}s")
}

/// Formats a duration in nanoseconds compactly (e.g., `"87.7 ms"`, `"1.42 s"`, `"420 us"`).
pub fn format_compact_dur(dur_ns: i64) -> String {
    if dur_ns <= 0 {
        return String::from("0 ms");
    }
    if dur_ns >= 1_000_000_000 {
        format!("{:.2} s", dur_ns as f64 / 1_000_000_000.0)
    } else if dur_ns >= 1_000_000 {
        format!("{:.1} ms", dur_ns as f64 / 1_000_000.0)
    } else if dur_ns >= 1_000 {
        format!("{:.0} us", dur_ns as f64 / 1_000.0)
    } else {
        format!("{dur_ns} ns")
    }
}

/// Builds a concise UI subtitle for a finding (e.g., `"main (TID 26303) • +223.38s • 87.7 ms"`).
pub fn format_finding_short_subtitle(
    thread_name: &str,
    tid: i32,
    formatted_time: &str,
    formatted_dur: &str,
) -> String {
    let tlabel = if !thread_name.is_empty() && tid > 0 {
        format!("{thread_name} (TID {tid})")
    } else if !thread_name.is_empty() {
        thread_name.to_string()
    } else if tid > 0 {
        format!("TID {tid}")
    } else {
        String::from("global")
    };
    if formatted_dur == "0 ms" {
        format!("{tlabel} • {formatted_time}")
    } else {
        format!("{tlabel} • {formatted_time} • {formatted_dur}")
    }
}

/// Returns true if `s` looks like a canonical Android package name (`com.foo.bar`).
#[inline]
pub fn is_android_package_name(s: &str) -> bool {
    let trimmed = s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.len() < 3 || !trimmed.contains('.') {
        return false;
    }
    let mut parts = trimmed.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    let mut first_chars = first.chars();
    let Some(c0) = first_chars.next() else {
        return false;
    };
    if !c0.is_ascii_alphabetic() {
        return false;
    }
    if !first_chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    let mut count = 1usize;
    for part in parts {
        if part.is_empty() {
            return false;
        }
        if !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// Strips NUL bytes and leading/trailing ASCII whitespace from protobuf strings.
#[inline]
pub fn clean_proto_str(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace())
}

/// Extracts an Android package name from `cmdline[0]` (e.g. `com.foo.bar:service` -> `com.foo.bar`).
#[inline]
pub fn extract_package_from_cmdline(cmdline: &str) -> Option<&str> {
    let first = cmdline
        .split(|c: char| c == '\0' || c.is_ascii_whitespace())
        .find(|part| !part.is_empty())?;
    let base = first.split(':').next().unwrap_or(first);
    if is_android_package_name(base) {
        Some(base)
    } else {
        None
    }
}

/// Extracts an Android package name from a SurfaceFlinger `FrameTimelineEvent.layer_name`
/// (e.g. `com.foo.bar/com.foo.bar.MainActivity#0` -> `com.foo.bar`).
#[inline]
pub fn extract_package_from_layer(layer_name: &str) -> Option<&str> {
    let trimmed = clean_proto_str(layer_name);
    if trimmed.is_empty() {
        return None;
    }
    let before_slash = trimmed.split('/').next().unwrap_or(trimmed);
    let before_hash = before_slash.split('#').next().unwrap_or(before_slash);
    let before_colon = before_hash.split(':').next().unwrap_or(before_hash);
    let candidate = before_colon
        .strip_prefix("SurfaceView[")
        .unwrap_or(before_colon)
        .trim_end_matches(']');
    if is_android_package_name(candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// Unified error type for the Rust trace engine (no panic/unwrap paths).
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("Serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Invalid file descriptor: {0}")]
    InvalidFd(i32),
    #[error("Trace format invalid or corrupted: {0}")]
    CorruptTrace(String),
    #[error("Query rejected: {0}")]
    InvalidQuery(String),
    #[error("Operation cancelled")]
    Cancelled,
    #[error("Buffer too small: need {needed} bytes, got {available}")]
    BufferTooSmall { needed: usize, available: usize },
    #[error("Internal error: {0}")]
    Internal(String),
}

pub type EngineResult<T> = Result<T, EngineError>;

/// Runtime memory budget queried strictly via POSIX `sysconf` (never hardcoded page sizes).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RuntimeMemoryBudget {
    pub page_size: usize,
    pub total_ram_bytes: u64,
    pub mmap_window_bytes: usize,
    pub sqlite_cache_kb: i64,
    pub sqlite_mmap_bytes: i64,
    pub app_warning_rss_bytes: u64,
    pub batch_size: usize,
}

impl RuntimeMemoryBudget {
    pub fn detect() -> Self {
        // SAFETY: `sysconf` with valid POSIX constants is thread-safe and pure.
        let raw_page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = if raw_page > 0 { raw_page as usize } else { 16384 };

        let raw_phys = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
        let total_ram_bytes = if raw_phys > 0 {
            (raw_phys as u64).saturating_mul(page_size as u64)
        } else {
            4u64 * 1024 * 1024 * 1024
        };

        // Fallback streaming mmap window aligned strictly to runtime page size.
        let raw_window = (total_ram_bytes / 66) as usize;
        let clamped_window = raw_window.clamp(16 * 1024 * 1024, 64 * 1024 * 1024);
        let mmap_window_bytes = ((clamped_window + page_size - 1) / page_size) * page_size;

        // Strictly bounded 16 MiB SQLite cache for safe Android 17 memory limits during bulk ingest.
        let sqlite_cache_kb = -16_384i64;

        let sqlite_mmap_bytes = if total_ram_bytes >= 3u64 * 1024 * 1024 * 1024 {
            (total_ram_bytes / 128).clamp(16 * 1024 * 1024, 64 * 1024 * 1024) as i64
        } else {
            0
        };

        // Warn when a traced app's RSS approaches ~22% of total device RAM.
        let app_warning_rss_bytes = (total_ram_bytes / 45)
            .saturating_mul(10)
            .clamp(512 * 1024 * 1024, 4u64 * 1024 * 1024 * 1024);

        // Flush Vec buffers every 10,000 rows so scudo allocator arenas stay compact.
        let batch_size = 10_000usize;

        Self {
            page_size,
            total_ram_bytes,
            mmap_window_bytes,
            sqlite_cache_kb,
            sqlite_mmap_bytes,
            app_warning_rss_bytes,
            batch_size,
        }
    }

    #[inline]
    pub fn align_down(&self, offset: u64) -> u64 {
        let p = self.page_size as u64;
        (offset / p) * p
    }
}

/// Read current process RSS bytes from `/proc/self/statm` using runtime page size.
pub fn read_self_rss_bytes(page_size: usize) -> u64 {
    let content = match std::fs::read_to_string("/proc/self/statm") {
        Ok(s) => s,
        Err(_) => return 0,
    };
    content
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse::<u64>().ok())
        .map(|pages| pages.saturating_mul(page_size as u64))
        .unwrap_or(0)
}

/// Lock-free atomic progress tracker polled from Kotlin UI without blocking ingestion.
pub struct ParseProgress {
    pub stage: AtomicU8,
    pub total_bytes: AtomicU64,
    pub bytes_read: AtomicU64,
    pub packets_parsed: AtomicU64,
    pub compressed_packets: AtomicU64,
    pub slices_ingested: AtomicU64,
    pub sched_ingested: AtomicU64,
    pub tracks_ingested: AtomicU64,
    pub min_ts_ns: AtomicI64,
    pub max_ts_ns: AtomicI64,
    pub rss_bytes: AtomicU64,
    pub cancelled: AtomicBool,
}

impl ParseProgress {
    pub const STAGE_IDLE: u8 = 0;
    pub const STAGE_DETECT: u8 = 1;
    pub const STAGE_DECOMPRESS: u8 = 2;
    pub const STAGE_INGEST: u8 = 3;
    pub const STAGE_INDEX: u8 = 4;
    pub const STAGE_ANALYZE: u8 = 5;
    pub const STAGE_DONE: u8 = 6;
    pub const STAGE_ERROR: u8 = 7;

    pub fn new(total_bytes: u64) -> Self {
        Self {
            stage: AtomicU8::new(Self::STAGE_IDLE),
            total_bytes: AtomicU64::new(total_bytes),
            bytes_read: AtomicU64::new(0),
            packets_parsed: AtomicU64::new(0),
            compressed_packets: AtomicU64::new(0),
            slices_ingested: AtomicU64::new(0),
            sched_ingested: AtomicU64::new(0),
            tracks_ingested: AtomicU64::new(0),
            min_ts_ns: AtomicI64::new(0),
            max_ts_ns: AtomicI64::new(0),
            rss_bytes: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        }
    }

    pub fn snapshot(&self) -> ParseProgressSnapshot {
        ParseProgressSnapshot {
            stage: self.stage.load(Ordering::Acquire),
            total_bytes: self.total_bytes.load(Ordering::Relaxed),
            bytes_read: self.bytes_read.load(Ordering::Relaxed),
            packets_parsed: self.packets_parsed.load(Ordering::Relaxed),
            compressed_packets: self.compressed_packets.load(Ordering::Relaxed),
            slices_ingested: self.slices_ingested.load(Ordering::Relaxed),
            sched_ingested: self.sched_ingested.load(Ordering::Relaxed),
            tracks_ingested: self.tracks_ingested.load(Ordering::Relaxed),
            min_ts_ns: self.min_ts_ns.load(Ordering::Relaxed),
            max_ts_ns: self.max_ts_ns.load(Ordering::Relaxed),
            rss_bytes: self.rss_bytes.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Acquire),
        }
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ParseProgressSnapshot {
    pub stage: u8,
    pub total_bytes: u64,
    pub bytes_read: u64,
    pub packets_parsed: u64,
    pub compressed_packets: u64,
    pub slices_ingested: u64,
    pub sched_ingested: u64,
    pub tracks_ingested: u64,
    pub min_ts_ns: i64,
    pub max_ts_ns: i64,
    pub rss_bytes: u64,
    pub cancelled: bool,
}

/// Contiguous arena/slab string interner avoiding per-string heap allocations.
pub struct StringArena {
    bytes: Vec<u8>,
    offsets: Vec<(u32, u32)>,
    lookup: AHashMap<u64, Vec<u32>>,
    hasher: ahash::RandomState,
}

impl Default for StringArena {
    fn default() -> Self {
        Self::with_capacity(256 * 1024, 4000)
    }
}

impl StringArena {
    pub fn with_capacity(byte_cap: usize, string_cap: usize) -> Self {
        let mut arena = Self {
            bytes: Vec::with_capacity(byte_cap),
            offsets: Vec::with_capacity(string_cap),
            lookup: AHashMap::with_capacity(string_cap),
            hasher: ahash::RandomState::with_seeds(
                0x9e37_79b9,
                0x7f4a_7c15,
                0xbf58_476d,
                0x94d0_49bb,
            ),
        };
        // Reserve id 0 as empty string.
        arena.offsets.push((0, 0));
        arena
    }

    #[inline]
    pub fn intern(&mut self, s: &str) -> u32 {
        if s.is_empty() {
            return 0;
        }
        let hash = self.hasher.hash_one(s.as_bytes());
        if let Some(bucket) = self.lookup.get(&hash) {
            for &id in bucket {
                if self.resolve(id) == s {
                    return id;
                }
            }
        }
        let start = self.bytes.len();
        if start + s.len() > u32::MAX as usize {
            return 0;
        }
        self.bytes.extend_from_slice(s.as_bytes());
        let id = self.offsets.len() as u32;
        self.offsets.push((start as u32, s.len() as u32));
        self.lookup.entry(hash).or_default().push(id);
        id
    }

    #[inline]
    pub fn resolve(&self, id: u32) -> &str {
        match self.offsets.get(id as usize) {
            Some(&(off, len)) => {
                let start = off as usize;
                let end = start.saturating_add(len as usize);
                if end <= self.bytes.len() {
                    std::str::from_utf8(&self.bytes[start..end]).unwrap_or("")
                } else {
                    ""
                }
            }
            None => "",
        }
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.offsets.len() <= 1
    }

    pub fn approx_bytes(&self) -> usize {
        self.bytes.capacity() + self.offsets.capacity() * std::mem::size_of::<(u32, u32)>()
    }

    pub fn clear_and_shrink(&mut self) {
        self.bytes.clear();
        self.bytes.shrink_to_fit();
        self.offsets.clear();
        self.offsets.push((0, 0));
        self.offsets.shrink_to_fit();
        self.lookup.clear();
        self.lookup.shrink_to_fit();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraceFormat {
    PerfettoProtobuf,
    PerfettoGzip,
    PerfettoZlib,
    PerfettoZip,
    SystraceHtml,
    RawFtraceText,
    ChromeTraceJson,
    Unknown,
}

impl TraceFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PerfettoProtobuf => "perfetto_pb",
            Self::PerfettoGzip => "perfetto_gz",
            Self::PerfettoZlib => "perfetto_zlib",
            Self::PerfettoZip => "perfetto_zip",
            Self::SystraceHtml => "systrace_html",
            Self::RawFtraceText => "raw_ftrace",
            Self::ChromeTraceJson => "chrome_json",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageRecord {
    pub name: String,
    pub uid: u64,
    pub debuggable: bool,
    pub profileable_from_shell: bool,
    pub version_code: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessRecord {
    pub upid: i64,
    pub pid: i32,
    pub ppid: i32,
    pub uid: i32,
    pub name: String,
    pub cmdline: String,
    #[serde(default)]
    pub package_name: String,
    #[serde(default)]
    pub is_android_app: bool,
    #[serde(default)]
    pub is_debuggable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessOverviewItem {
    pub upid: i64,
    pub pid: i32,
    pub uid: i32,
    pub package_name: String,
    pub process_name: String,
    pub display_label: String,
    pub is_android_app: bool,
    pub is_debuggable: bool,
    pub slice_count: i64,
    pub frame_count: i64,
    pub thread_count: i64,
    pub bug_count: usize,
    pub min_ts: i64,
    pub max_ts: i64,
    #[serde(rename = "appMinNs")]
    pub app_min_ns: i64,
    #[serde(rename = "appMaxNs")]
    pub app_max_ns: i64,
    // Backward-compatible aliases consumed by existing thin Kotlin shell.
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "slice_count")]
    pub slice_count_snake: i64,
    #[serde(rename = "formattedStats", default)]
    pub formatted_stats: String,
}

/// Returns true for Linux kernel thread names that must never be attributed to user Android apps.
#[inline]
pub fn is_kernel_thread_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    const KERNEL_PREFIXES: &[&str] = &[
        "kworker/",
        "rcu",
        "ksoftirqd/",
        "migration/",
        "watchdog/",
        "kswapd",
        "sugov:",
        "irq/",
        "cpuhp/",
        "khungtaskd",
        "kcompactd",
        "kthreadd",
        "oom_reaper",
        "kblockd",
        "dmcrypt_",
        "f2fs_ckpt",
        "jbd2/",
    ];
    KERNEL_PREFIXES.iter().any(|p| lower.starts_with(p))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadRecord {
    pub utid: i64,
    pub tid: i32,
    pub upid: i64,
    pub name: String,
    pub is_main_thread: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackRecord {
    pub id: i64,
    pub name: String,
    pub track_type: String,
    pub upid: Option<i64>,
    pub utid: Option<i64>,
    pub parent_id: Option<i64>,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SliceRecord {
    pub id: i64,
    pub track_id: i64,
    pub ts: i64,
    pub dur: i64,
    pub depth: i32,
    pub name_id: u32,
    pub category_id: u32,
    pub arg_set_id: Option<i64>,
    pub parent_id: Option<i64>,
    pub utid: Option<i64>,
    pub upid: Option<i64>,
    pub self_dur: i64,
    #[serde(default)]
    pub is_incomplete: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SchedRecord {
    pub ts: i64,
    pub dur: i64,
    pub cpu: i32,
    pub utid: i64,
    pub end_state_id: u32,
    pub prio: i32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ThreadStateRecord {
    pub ts: i64,
    pub dur: i64,
    pub utid: i64,
    pub cpu: i32,
    pub state: ThreadStateKind,
    pub io_wait: i8,
    pub blocked_function_id: u32,
    pub waker_utid: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum ThreadStateKind {
    Running = 0,
    Runnable = 1,
    Sleeping = 2,
    UninterruptibleSleep = 3,
    Stopped = 4,
    Dead = 5,
    Unknown = 255,
}

impl ThreadStateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Runnable => "R",
            Self::Sleeping => "S",
            Self::UninterruptibleSleep => "D",
            Self::Stopped => "T",
            Self::Dead => "X",
            Self::Unknown => "?",
        }
    }

    pub fn from_kernel_prev_state(prev_state: u64) -> Self {
        if prev_state == 0 {
            Self::Runnable
        } else if (prev_state & 0x02) != 0 {
            Self::UninterruptibleSleep
        } else if (prev_state & 0x01) != 0 {
            Self::Sleeping
        } else if (prev_state & 0x04) != 0 || (prev_state & 0x08) != 0 {
            Self::Stopped
        } else if (prev_state & 0x10) != 0 || (prev_state & 0x20) != 0 || (prev_state & 0x40) != 0 {
            Self::Dead
        } else {
            Self::Sleeping
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CounterRecord {
    pub ts: i64,
    pub track_id: i64,
    pub value: f64,
    pub arg_set_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArgRecord {
    pub arg_set_id: i64,
    pub key: String,
    pub value_type: String,
    pub int_value: Option<i64>,
    pub real_value: Option<f64>,
    pub string_value: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FlowRecord {
    pub flow_id: i64,
    pub slice_out: i64,
    pub slice_in: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidLogRecord {
    pub ts: i64,
    pub upid: Option<i64>,
    pub utid: Option<i64>,
    pub pid: i32,
    pub tid: i32,
    pub prio: i32,
    pub tag: String,
    pub msg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameTimelineRecord {
    pub ts: i64,
    pub dur: i64,
    pub upid: Option<i64>,
    pub pid: i32,
    pub layer_name: String,
    pub display_frame_token: i64,
    pub surface_frame_token: i64,
    pub is_expected: bool,
    pub is_display_frame: bool,
    pub present_type: String,
    pub jank_type: i32,
    pub jank_label: String,
    pub on_time_finish: bool,
    pub gpu_composition: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinderTxnRecord {
    pub debug_id: i64,
    pub ts: i64,
    pub dur: i64,
    pub client_utid: i64,
    pub client_upid: i64,
    pub server_pid: i32,
    pub server_tid: i32,
    pub code: i32,
    pub flags: i32,
    pub is_reply: bool,
    pub interface_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeapGraphObjectRecord {
    pub upid: i64,
    pub graph_object_id: i64,
    pub class_name: String,
    pub self_size: i64,
    pub root_type: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct HeapGraphReferenceRecord {
    pub upid: i64,
    pub owner_object_id: i64,
    pub owned_object_id: i64,
    pub field_name_id: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallstackSampleRecord {
    pub ts: i64,
    pub upid: i64,
    pub utid: Option<i64>,
    pub source_type: String,
    pub callstack_key: String,
    pub self_count: i64,
    pub self_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceSummary {
    pub format: String,
    pub file_size_bytes: u64,
    pub start_ts_ns: i64,
    pub end_ts_ns: i64,
    pub duration_ms: f64,
    pub process_count: i64,
    pub thread_count: i64,
    pub track_count: i64,
    pub slice_count: i64,
    pub sched_count: i64,
    pub counter_count: i64,
    pub log_count: i64,
    pub frame_count: i64,
    pub binder_count: i64,
    pub heap_object_count: i64,
    pub callstack_sample_count: i64,
    pub packets_lost: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Severity {
    Low = 0,
    Medium = 1,
    High = 2,
    Critical = 3,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "Critical",
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low",
        }
    }

    pub fn penalty(self) -> i32 {
        match self {
            Self::Critical => 18,
            Self::High => 9,
            Self::Medium => 4,
            Self::Low => 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BugFinding {
    pub id: String,
    pub severity: Severity,
    pub category: String,
    pub title: String,
    pub ts_ns: i64,
    pub dur_ns: i64,
    pub thread_name: String,
    pub tid: i32,
    pub slice_id: Option<i64>,
    #[serde(default)]
    pub upid: Option<i64>,
    #[serde(default)]
    pub package_name: String,
    pub evidence_summary: String,
    pub root_cause: String,
    pub improvement_action: String,
    #[serde(rename = "formattedTime", default)]
    pub formatted_time: String,
    #[serde(rename = "formattedDur", default)]
    pub formatted_dur: String,
    #[serde(rename = "shortSubtitle", default)]
    pub short_subtitle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppHealthScore {
    pub upid: i64,
    pub pid: i32,
    pub package_name: String,
    pub display_name: String,
    pub is_android_app: bool,
    pub health_score: u8,
    pub total_findings: usize,
    pub critical_count: usize,
    pub high_count: usize,
    pub medium_count: usize,
    pub low_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImprovementItem {
    pub rank: u32,
    pub category: String,
    pub priority: Severity,
    pub title: String,
    pub finding_count: usize,
    pub total_impact_ms: f64,
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub health_score: u8,
    pub target_upid: Option<i64>,
    pub total_findings: usize,
    pub critical_count: usize,
    pub high_count: usize,
    pub medium_count: usize,
    pub low_count: usize,
    pub findings: Vec<BugFinding>,
    pub top_improvements: Vec<ImprovementItem>,
    #[serde(default)]
    pub app_health_scores: Vec<AppHealthScore>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub elapsed_ms: f64,
    pub truncated: bool,
    pub row_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PivotRequest {
    pub group_by: String,
    pub ts_start: Option<i64>,
    pub ts_end: Option<i64>,
    pub upid: Option<i64>,
    pub track_ids: Vec<i64>,
    pub sort_by: String,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PivotRow {
    pub group_key: String,
    pub count: i64,
    pub sum_dur_ms: f64,
    pub avg_dur_ms: f64,
    pub max_dur_ms: f64,
    pub p95_dur_ms: f64,
    pub self_time_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlamegraphRequest {
    pub source: String,
    pub upid: Option<i64>,
    pub utid: Option<i64>,
    pub ts_start: Option<i64>,
    pub ts_end: Option<i64>,
    pub search: Option<String>,
    pub pivot: Option<String>,
    pub max_depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlamegraphNode {
    pub id: u32,
    pub parent_id: i32,
    pub depth: u16,
    pub name: String,
    pub cumulative_value: f64,
    pub self_value: f64,
    pub count: u64,
    pub x_start: f32,
    pub x_width: f32,
    pub matched_search: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlamegraphResult {
    pub source: String,
    pub unit: String,
    pub total_value: f64,
    pub nodes: Vec<FlamegraphNode>,
}
