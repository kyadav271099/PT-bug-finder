//! Zero-copy binary viewport exporter packing visible tracks, slices, sched blocks,
//! thread states, counters, jank markers, flow edges, flamegraph rects, and a shared
//! UTF-8 string pool into a fixed little-endian layout for direct C++20 Vulkan upload.
//!
//! All structs use `#[repr(C)]` with explicit padding and compile-time size assertions
//! matching 1:1 with C++20 `static_assert(sizeof(...))` declarations.

use std::mem::size_of;
use std::sync::{Mutex, OnceLock};

use ahash::{AHashMap, AHashSet};
use rusqlite::{params, types::Value, Connection};

use crate::db::{query_max_slice_dur, query_table_bounds};
use crate::models::{
    EngineError, EngineResult, FlamegraphResult, MAX_SLICE_LOOKBACK_CAP_NS, MIN_VALID_TRACE_TS_NS,
};

pub const VIEWPORT_MAGIC: u32 = 0x5054_4246; // "PTBF"
pub const VIEWPORT_FORMAT_VERSION: u32 = 1;
const MAX_VISIBLE_TRACKS: usize = 60;
const MAX_TIMELINE_SLICES: usize = 6_000;
const MAX_TIMELINE_SCHEDS: usize = 4_000;
const MAX_TIMELINE_STATES: usize = 1_500;
const MAX_TIMELINE_COUNTERS: usize = 1_500;
const MAX_TIMELINE_JANKS: usize = 1_000;
const MAX_TIMELINE_FLOWS: usize = 400;
const MAX_FLAME_RECTS: usize = 1_400;
const DEFAULT_TRACK_HEIGHT_PX: f32 = 42.0;
const DEFAULT_VIEWPORT_HEIGHT_PX: f32 = 1_400.0;

pub const VIEWPORT_MODE_TIMELINE: u8 = 0;
pub const VIEWPORT_MODE_FLAMEGRAPH: u8 = 1;

const MIN_SLICES_PER_TRACK: usize = 32;

#[derive(Debug, Clone)]
struct OrderedTrackEntry {
    track_id: i64,
    name: String,
    kind: u32, // 0 = thread, 1 = counter, 2 = async/virtual
    flags: u32,
    upid: i32,
    utid: i32,
    is_pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackOrderKey {
    start_ts_ns: i64,
    end_ts_ns: i64,
    db_track_count: i64,
    target_upid: Option<i64>,
    hide_empty_tracks: bool,
}

struct CachedTrackOrder {
    key: TrackOrderKey,
    entries: Vec<OrderedTrackEntry>,
    active_cpus: Vec<i32>,
    has_logcat_virtual: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ViewportCacheKey {
    trace_lo: i64,
    trace_hi: i64,
    db_track_count: i64,
    mode: u8,
    target_upid: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedViewportEntry {
    query_hash: u64,
    bytes_len: usize,
    content_hash: u64,
}

static TRACK_ORDER_CACHE: OnceLock<Mutex<Option<CachedTrackOrder>>> = OnceLock::new();
static LAST_VIEWPORT_CACHE: OnceLock<Mutex<AHashMap<ViewportCacheKey, CachedViewportEntry>>> =
    OnceLock::new();

fn track_order_store() -> &'static Mutex<Option<CachedTrackOrder>> {
    TRACK_ORDER_CACHE.get_or_init(|| Mutex::new(None))
}

fn last_viewport_cache_store() -> &'static Mutex<AHashMap<ViewportCacheKey, CachedViewportEntry>> {
    LAST_VIEWPORT_CACHE.get_or_init(|| Mutex::new(AHashMap::new()))
}

#[inline]
fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

#[inline]
fn hash_pod<T: Copy>(h: u64, value: &T) -> u64 {
    let sz = size_of::<T>();
    // SAFETY: `T` is `#[repr(C)]` POD of fixed little-endian scalar fields.
    let src = unsafe { std::slice::from_raw_parts((value as *const T) as *const u8, sz) };
    fnv1a_update(h, src)
}

#[inline]
fn hash_pod_slice<T: Copy>(h: u64, items: &[T]) -> u64 {
    if items.is_empty() {
        return h;
    }
    let byte_len = items.len() * size_of::<T>();
    // SAFETY: `T` is `#[repr(C)]` POD; slice memory is valid and initialized for `byte_len`.
    let src = unsafe { std::slice::from_raw_parts(items.as_ptr() as *const u8, byte_len) };
    fnv1a_update(h, src)
}

#[inline]
fn compute_viewport_hash(
    mode: u8,
    target_upid: Option<i64>,
    scroll_y_bucket: i32,
    win_start: i64,
    win_end: i64,
    hide_empty_tracks: bool,
    db_track_count: i64,
    max_slices: usize,
    flame_sig: (usize, u64),
) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    h = fnv1a_update(h, &[mode, hide_empty_tracks as u8]);
    h = fnv1a_update(h, &target_upid.unwrap_or(0).to_le_bytes());
    h = fnv1a_update(h, &scroll_y_bucket.to_le_bytes());
    h = fnv1a_update(h, &win_start.to_le_bytes());
    h = fnv1a_update(h, &win_end.to_le_bytes());
    h = fnv1a_update(h, &db_track_count.to_le_bytes());
    h = fnv1a_update(h, &(max_slices as u64).to_le_bytes());
    h = fnv1a_update(h, &(flame_sig.0 as u64).to_le_bytes());
    fnv1a_update(h, &flame_sig.1.to_le_bytes())
}

/// Invalidates the cached timeline track order and viewport dedup hash
/// (call on trace open, close, or memory trim).
pub fn clear_track_order_cache() {
    if let Ok(mut guard) = track_order_store().lock() {
        *guard = None;
    }
    if let Ok(mut guard) = last_viewport_cache_store().lock() {
        guard.clear();
    }
}

fn counter_sort_rank(name: &str) -> u8 {
    match name {
        "mem.rss" => 0,
        "mem.rss.anon" => 1,
        "mem.rss.file" => 2,
        "mem.swap" => 3,
        "oom_score_adj" => 4,
        _ if name.starts_with("mem.") => 5,
        _ if name.starts_with("CPU ") => 6,
        _ => 7,
    }
}

#[inline]
fn is_key_memory_counter(name: &str) -> bool {
    matches!(
        name,
        "mem.rss" | "mem.rss.anon" | "mem.rss.file" | "mem.swap" | "oom_score_adj" | "gpu_mem" | "gpu_mem.total"
    ) || name.starts_with("gpu_mem")
}

fn get_or_build_track_order(
    conn: &Connection,
    start_ts_ns: i64,
    end_ts_ns: i64,
    target_upid: Option<i64>,
    hide_empty_tracks: bool,
    db_track_count: i64,
) -> (Vec<OrderedTrackEntry>, Vec<i32>, bool) {
    let key = TrackOrderKey {
        start_ts_ns,
        end_ts_ns,
        db_track_count,
        target_upid,
        hide_empty_tracks,
    };
    if let Ok(guard) = track_order_store().lock() {
        if let Some(ref cached) = *guard {
            if cached.key == key {
                return (
                    cached.entries.clone(),
                    cached.active_cpus.clone(),
                    cached.has_logcat_virtual,
                );
            }
        }
    }

    let mut entries: Vec<OrderedTrackEntry> = Vec::new();
    let mut active_cpus: Vec<i32> = Vec::new();

    // Collect CPU sched tracks (capped at 8 cores) — placed AFTER app slice tracks so slices never get pushed out.
    let mut cpu_entries: Vec<OrderedTrackEntry> = Vec::new();
    if let Ok(mut cstmt) =
        conn.prepare("SELECT DISTINCT cpu FROM sched WHERE cpu >= 0 ORDER BY cpu ASC LIMIT 8")
    {
        if let Ok(mut crows) = cstmt.query([]) {
            while let Ok(Some(r)) = crows.next() {
                if let Ok(cpu) = r.get::<_, i32>(0) {
                    active_cpus.push(cpu);
                    cpu_entries.push(OrderedTrackEntry {
                        track_id: -(1000 + cpu as i64),
                        name: format!("CPU {cpu}"),
                        kind: 2,
                        flags: 1,
                        upid: 0,
                        utid: 0,
                        is_pinned: false,
                    });
                }
            }
        };
    }

    // Group 2: FrameTimeline jank track (strictly target_upid when selected, excluding NonAnimating-only rows).
    let frame_count: i64 = match target_upid {
        Some(u) => conn
            .query_row(
                "SELECT COUNT(*) FROM frame_timeline
                 WHERE upid = ?1 AND is_expected = 0
                   AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)",
                params![u],
                |r| r.get(0),
            )
            .unwrap_or(0),
        None => conn
            .query_row(
                "SELECT COUNT(*) FROM frame_timeline
                 WHERE is_expected = 0
                   AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0),
    };
    if frame_count > 0 {
        entries.push(OrderedTrackEntry {
            track_id: -2000,
            name: String::from("FrameTimeline"),
            kind: 2,
            flags: 1,
            upid: target_upid.unwrap_or(0) as i32,
            utid: 0,
            is_pinned: false,
        });
    }

    // Collect slice counts per track so hot threads always rank first deterministically.
    let mut slice_counts: AHashMap<i64, i64> = AHashMap::new();
    match target_upid {
        Some(u) => {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT s.track_id, COUNT(*) FROM slice s
                 JOIN track tr ON tr.id = s.track_id
                 WHERE tr.upid = ?1
                 GROUP BY s.track_id",
            ) {
                if let Ok(mut rows) = stmt.query(params![u]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(tid), Ok(cnt)) = (r.get::<_, i64>(0), r.get::<_, i64>(1)) {
                            slice_counts.insert(tid, cnt);
                        }
                    }
                };
            }
        }
        None => {
            if let Ok(mut stmt) = conn.prepare("SELECT track_id, COUNT(*) FROM slice GROUP BY track_id") {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(tid), Ok(cnt)) = (r.get::<_, i64>(0), r.get::<_, i64>(1)) {
                            slice_counts.insert(tid, cnt);
                        }
                    }
                };
            }
        }
    }

    // Groups 3..6: Real tracks (main+RenderThread -> other slice-bearing -> counters -> zero-slice).
    let mut ranked: Vec<(u8, u8, i64, String, OrderedTrackEntry)> = Vec::new();
    let collect_row = |r: &rusqlite::Row<'_>,
                       out: &mut Vec<(u8, u8, i64, String, OrderedTrackEntry)>,
                       sc: &AHashMap<i64, i64>|
     -> rusqlite::Result<()> {
        let tid: i64 = r.get(0)?;
        let name: String = r.get(1)?;
        let ttype: String = r.get(2)?;
        let upid: i32 = r.get(3)?;
        let utid: i32 = r.get(4)?;
        let is_main: i32 = r.get(5)?;
        let cnt = sc.get(&tid).copied().unwrap_or(0);
        let kind = match ttype.as_str() {
            "counter" => 1u32,
            "async" => 2u32,
            _ => 0u32,
        };
        let lower = name.to_ascii_lowercase();
        let is_primary_ui = kind == 0 && (is_main != 0 || lower.contains("renderthread"));
        let (group, subrank, neg_cnt) = if kind == 1 {
            (7u8, counter_sort_rank(&name), 0i64)
        } else if is_primary_ui && cnt > 0 {
            let main_first = if is_main != 0 { 0u8 } else { 1u8 };
            (3u8, main_first, -cnt)
        } else if cnt > 0 {
            (4u8, 0u8, -cnt)
        } else if is_primary_ui {
            let main_first = if is_main != 0 { 0u8 } else { 1u8 };
            (5u8, main_first, 0i64)
        } else {
            (6u8, 0u8, 0i64)
        };
        let entry = OrderedTrackEntry {
            track_id: tid,
            name: name.clone(),
            kind,
            flags: 0,
            upid,
            utid,
            is_pinned: false,
        };
        out.push((group, subrank, neg_cnt, name, entry));
        Ok(())
    };

    match target_upid {
        Some(u) => {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT tr.id, tr.name, tr.track_type, COALESCE(tr.upid, 0), COALESCE(tr.utid, 0), COALESCE(t.is_main_thread, 0)
                 FROM track tr
                 LEFT JOIN thread t ON t.utid = tr.utid
                 WHERE tr.upid = ?1",
            ) {
                if let Ok(mut rows) = stmt.query(params![u]) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = collect_row(r, &mut ranked, &slice_counts);
                    }
                };
            }
        }
        None => {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT tr.id, tr.name, tr.track_type, COALESCE(tr.upid, 0), COALESCE(tr.utid, 0), COALESCE(t.is_main_thread, 0)
                 FROM track tr
                 LEFT JOIN thread t ON t.utid = tr.utid",
            ) {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = collect_row(r, &mut ranked, &slice_counts);
                    }
                };
            }
        }
    }

    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.track_id.cmp(&b.4.track_id))
    });
    // Strictly order: 1) Pinned, 2) FrameTimeline, 3) main/RenderThread, 4) slice_count DESC,
    // 5) CPU sched (top 8 cores), 6) State/zero-slice tracks (omitted when hide_empty_tracks),
    // 7) Key counter tracks (capped at 6 when hide_empty_tracks).
    let mut deferred_tail: Vec<OrderedTrackEntry> = Vec::new();
    let mut key_counter_count = 0usize;
    for (group, _, _, _, entry) in ranked {
        if entry.is_pinned || group <= 4 {
            entries.push(entry);
        } else if hide_empty_tracks {
            if group == 7 && is_key_memory_counter(&entry.name) && key_counter_count < 6 {
                key_counter_count += 1;
                deferred_tail.push(entry);
            }
        } else {
            deferred_tail.push(entry);
        }
    }
    entries.extend(cpu_entries);
    entries.extend(deferred_tail);

    let mut has_logcat_virtual = false;
    if entries.is_empty() {
        let log_count: i64 = match target_upid {
            Some(u) => conn
                .query_row(
                    "SELECT COUNT(*) FROM android_logs WHERE upid = ?1",
                    params![u],
                    |r| r.get(0),
                )
                .unwrap_or(0),
            None => conn
                .query_row("SELECT COUNT(*) FROM android_logs", [], |r| r.get(0))
                .unwrap_or(0),
        };
        if log_count > 0 {
            has_logcat_virtual = true;
            entries.push(OrderedTrackEntry {
                track_id: -3000,
                name: String::from("Android Logcat"),
                kind: 2,
                flags: 1,
                upid: target_upid.unwrap_or(0) as i32,
                utid: 0,
                is_pinned: false,
            });
        }
    }

    if let Ok(mut guard) = track_order_store().lock() {
        *guard = Some(CachedTrackOrder {
            key,
            entries: entries.clone(),
            active_cpus: active_cpus.clone(),
            has_logcat_virtual,
        });
    }
    (entries, active_cpus, has_logcat_virtual)
}

/// Optional culling parameters passed from `nativePopulateViewportBuffer`.
#[derive(Debug, Clone, Copy)]
pub struct ViewportFilter {
    pub mode: u8, // 0 = TIMELINE, 1 = FLAMEGRAPH
    pub target_upid: Option<i64>,
    pub scroll_y: f32,
    pub viewport_height_px: f32,
    pub track_height_px: f32,
    pub hide_empty_tracks: bool,
}

impl Default for ViewportFilter {
    fn default() -> Self {
        Self {
            mode: VIEWPORT_MODE_TIMELINE,
            target_upid: None,
            scroll_y: 0.0,
            viewport_height_px: 0.0,
            track_height_px: 0.0,
            hide_empty_tracks: true,
        }
    }
}

/// Fixed 112-byte header located at byte offset 0 of the output `DirectByteBuffer`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewportHeader {
    pub magic: u32,
    pub version: u32,
    pub total_bytes: u32,
    pub flags: u32,
    pub ts_start_ns: i64,
    pub ts_end_ns: i64,
    pub track_offset: u32,
    pub track_count: u32,
    pub slice_offset: u32,
    pub slice_count: u32,
    pub sched_offset: u32,
    pub sched_count: u32,
    pub state_offset: u32,
    pub state_count: u32,
    pub counter_offset: u32,
    pub counter_count: u32,
    pub jank_offset: u32,
    pub jank_count: u32,
    pub flow_offset: u32,
    pub flow_count: u32,
    pub flame_offset: u32,
    pub flame_count: u32,
    pub string_pool_offset: u32,
    pub string_pool_bytes: u32,
    pub total_track_count: u32,
    pub total_content_height_px: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinaryTrack {
    pub track_id: i64,
    pub name_offset: u32,
    pub name_len: u32,
    pub kind: u32, // 0 = thread, 1 = counter, 2 = async
    pub flags: u32,
    pub upid: i32,
    pub utid: i32,
    pub world_index: u32,
    pub y_offset: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinarySlice {
    pub slice_id: i64,
    pub track_index: u32,
    pub depth: u16,
    pub flags: u16,
    pub ts_start_ns: i64,
    pub dur_ns: i64,
    pub name_offset: u32,
    pub name_len: u32,
    pub color_rgba: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinarySched {
    pub ts_start_ns: i64,
    pub dur_ns: i64,
    pub cpu: i32,
    pub prio: i32,
    pub utid: i32,
    pub color_rgba: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinaryThreadState {
    pub ts_start_ns: i64,
    pub dur_ns: i64,
    pub utid: i32,
    pub state_code: u8,
    pub io_wait: u8,
    pub reserved: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinaryCounterPoint {
    pub ts_ns: i64,
    pub value: f64,
    pub track_index: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinaryJankMarker {
    pub ts_start_ns: i64,
    pub dur_ns: i64,
    pub pid: i32,
    pub jank_mask: u32,
    pub color_rgba: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinaryFlowEdge {
    pub flow_id: i64,
    pub slice_out: i64,
    pub slice_in: i64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BinaryFlameRect {
    pub x_start: f32,
    pub x_width: f32,
    pub depth: u16,
    pub flags: u16, // bit 0 = matched_search
    pub name_offset: u32,
    pub name_len: u32,
    pub color_rgba: u32,
    pub value: f64,
}

// Compile-time ABI layout guarantees for C++20 `static_assert` parity.
const _: [(); 112] = [(); size_of::<ViewportHeader>()];
const _: [(); 40] = [(); size_of::<BinaryTrack>()];
const _: [(); 48] = [(); size_of::<BinarySlice>()];
const _: [(); 32] = [(); size_of::<BinarySched>()];
const _: [(); 24] = [(); size_of::<BinaryThreadState>()];
const _: [(); 24] = [(); size_of::<BinaryCounterPoint>()];
const _: [(); 32] = [(); size_of::<BinaryJankMarker>()];
const _: [(); 24] = [(); size_of::<BinaryFlowEdge>()];
const _: [(); 32] = [(); size_of::<BinaryFlameRect>()];

struct StrPool {
    buf: Vec<u8>,
    map: AHashMap<String, (u32, u32)>,
}

impl StrPool {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            map: AHashMap::new(),
        }
    }

    fn intern(&mut self, s: &str) -> (u32, u32) {
        if s.is_empty() {
            return (0, 0);
        }
        if let Some(&pair) = self.map.get(s) {
            return pair;
        }
        let off = self.buf.len() as u32;
        let len = s.len() as u32;
        self.buf.extend_from_slice(s.as_bytes());
        self.map.insert(s.to_string(), (off, len));
        (off, len)
    }
}

/// Deterministic FNV-1a-derived perceptually pleasant RGBA palette color matching Perfetto style.
#[inline]
pub fn hash_slice_color(name: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    let palette: [u32; 8] = [
        0xFF22D3EE, // cyan
        0xFF38BDF8, // sky
        0xFF34D399, // emerald
        0xFFA78BFA, // violet
        0xFFFBBF24, // amber
        0xFFF97316, // orange
        0xFFFB7185, // rose
        0xFF60A5FA, // blue
    ];
    palette[(h as usize) % palette.len()]
}

fn push_slice_row(
    r: &rusqlite::Row<'_>,
    pool: &mut StrPool,
    track_idx_map: &mut AHashMap<i64, u32>,
    tracks: &mut Vec<BinaryTrack>,
    slice_ids_visible: &mut AHashSet<i64>,
    slices: &mut Vec<BinarySlice>,
    track_height_px: f32,
) -> rusqlite::Result<()> {
    let sid: i64 = r.get(0)?;
    let trk: i64 = r.get(1)?;
    let ts: i64 = r.get(2)?;
    let dur: i64 = r.get(3)?;
    let depth: i32 = r.get(4)?;
    let name: String = r.get(5)?;
    let (no, nl) = pool.intern(&name);
    let trk_idx = match track_idx_map.get(&trk).copied() {
        Some(idx) => idx,
        None => {
            let idx = tracks.len() as u32;
            let (tno, tnl) = pool.intern(&format!("Track {trk}"));
            track_idx_map.insert(trk, idx);
            tracks.push(BinaryTrack {
                track_id: trk,
                name_offset: tno,
                name_len: tnl,
                kind: 0,
                flags: 0,
                upid: 0,
                utid: 0,
                world_index: idx,
                y_offset: idx as f32 * track_height_px,
            });
            idx
        }
    };
    slice_ids_visible.insert(sid);
    slices.push(BinarySlice {
        slice_id: sid,
        track_index: trk_idx,
        depth: depth.clamp(0, u16::MAX as i32) as u16,
        flags: if dur == 0 { 1 } else { 0 },
        ts_start_ns: ts,
        dur_ns: dur,
        name_offset: no,
        name_len: nl,
        color_rgba: hash_slice_color(&name),
        reserved: 0,
    });
    Ok(())
}

fn push_sched_row(
    r: &rusqlite::Row<'_>,
    cpu_ids: &mut Vec<i32>,
    scheds: &mut Vec<BinarySched>,
) -> rusqlite::Result<()> {
    let cpu: i32 = r.get(2)?;
    let utid: i32 = r.get(4)?;
    if !cpu_ids.contains(&cpu) && cpu_ids.len() < 32 {
        cpu_ids.push(cpu);
    }
    scheds.push(BinarySched {
        ts_start_ns: r.get(0)?,
        dur_ns: r.get(1)?,
        cpu,
        prio: r.get(3)?,
        utid,
        color_rgba: hash_slice_color(&format!("utid_{utid}")),
    });
    Ok(())
}

fn push_state_row(
    r: &rusqlite::Row<'_>,
    states: &mut Vec<BinaryThreadState>,
) -> rusqlite::Result<()> {
    let st_str: String = r.get(3)?;
    let code = match st_str.trim().to_ascii_lowercase().as_str() {
        "running" => 0,
        "r" | "r+" | "runnable" => 1,
        "s" | "sleeping" => 2,
        "d" | "dk" | "uninterruptible" => 3,
        "t" | "stopped" => 4,
        "x" | "dead" => 5,
        _ => 255,
    };
    states.push(BinaryThreadState {
        ts_start_ns: r.get(0)?,
        dur_ns: r.get(1)?,
        utid: r.get(2)?,
        state_code: code,
        io_wait: r.get::<_, i32>(4)? as u8,
        reserved: 0,
    });
    Ok(())
}

fn push_counter_row(
    r: &rusqlite::Row<'_>,
    pool: &mut StrPool,
    track_idx_map: &mut AHashMap<i64, u32>,
    tracks: &mut Vec<BinaryTrack>,
    counters: &mut Vec<BinaryCounterPoint>,
    track_height_px: f32,
) -> rusqlite::Result<()> {
    let trk: i64 = r.get(2)?;
    let trk_idx = match track_idx_map.get(&trk).copied() {
        Some(idx) => idx,
        None => {
            let idx = tracks.len() as u32;
            let (tno, tnl) = pool.intern(&format!("Counter {trk}"));
            track_idx_map.insert(trk, idx);
            tracks.push(BinaryTrack {
                track_id: trk,
                name_offset: tno,
                name_len: tnl,
                kind: 1,
                flags: 0,
                upid: 0,
                utid: 0,
                world_index: idx,
                y_offset: idx as f32 * track_height_px,
            });
            idx
        }
    };
    counters.push(BinaryCounterPoint {
        ts_ns: r.get(0)?,
        value: r.get(1)?,
        track_index: trk_idx,
        reserved: 0,
    });
    Ok(())
}

fn push_jank_row(
    r: &rusqlite::Row<'_>,
    janks: &mut Vec<BinaryJankMarker>,
) -> rusqlite::Result<()> {
    let mask: u32 = r.get::<_, i32>(3)? as u32;
    janks.push(BinaryJankMarker {
        ts_start_ns: r.get(0)?,
        dur_ns: r.get(1)?,
        pid: r.get(2)?,
        jank_mask: mask,
        color_rgba: if (mask & (64 | 32 | 16)) != 0 {
            0xFFEF4444
        } else {
            0xFFF59E0B
        },
        reserved: 0,
    });
    Ok(())
}

fn resolve_viewport_window(conn: &Connection, req_start: i64, req_end: i64) -> (i64, i64) {
    if req_end > req_start {
        return (req_start, req_end);
    }
    if let Ok((lo, hi)) = conn.query_row(
        "SELECT start_ts, end_ts FROM trace_bounds LIMIT 1",
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    ) {
        if hi > lo {
            return (lo, hi);
        }
    }
    let (lo, hi) = query_table_bounds(conn);
    if hi > lo {
        (lo, hi)
    } else if lo > 0 {
        (lo, lo.saturating_add(1_000_000))
    } else {
        (0, 1_000_000)
    }
}

fn query_trace_bounds_fast(conn: &Connection) -> (i64, i64) {
    if let Ok((lo, hi)) = conn.query_row(
        "SELECT start_ts, end_ts FROM trace_bounds LIMIT 1",
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    ) {
        if hi > lo {
            return (lo, hi);
        }
    }
    query_table_bounds(conn)
}

fn build_in_placeholders(count: usize, start_index: usize) -> String {
    (0..count)
        .map(|i| format!("?{}", start_index + i))
        .collect::<Vec<_>>()
        .join(",")
}

/// Backward-compatible wrapper exporting without process/vertical track culling.
pub fn export_viewport_into(
    conn: &Connection,
    ts_start_ns: i64,
    ts_end_ns: i64,
    max_slices: usize,
    flamegraph: Option<&FlamegraphResult>,
    dst: &mut [u8],
) -> EngineResult<usize> {
    export_viewport_culled(
        conn,
        ts_start_ns,
        ts_end_ns,
        max_slices,
        flamegraph,
        &ViewportFilter::default(),
        dst,
    )
}

/// Export visible viewport window `[ts_start_ns, ts_end_ns]` with 2.5x horizontal overscan
/// and optional vertical/process track culling into caller's DirectByteBuffer slice.
/// Returns total bytes written, or `EngineError::BufferTooSmall` with exact required byte count.
pub fn export_viewport_culled(
    conn: &Connection,
    ts_start_ns: i64,
    ts_end_ns: i64,
    max_slices: usize,
    flamegraph: Option<&FlamegraphResult>,
    filter: &ViewportFilter,
    dst: &mut [u8],
) -> EngineResult<usize> {
    let (raw_start, raw_end) = resolve_viewport_window(conn, ts_start_ns, ts_end_ns);
    let (trace_lo, trace_hi) = query_trace_bounds_fast(conn);

    // Shift/clamp horizontal pan window cleanly inside valid trace bounds so panning past either end
    // never drifts into empty `slices=0` gaps, then apply 2.5x horizontal overscan (0.75x each side).
    let (win_start, win_end) = if trace_hi > trace_lo {
        let floor = if trace_lo > MIN_VALID_TRACE_TS_NS {
            trace_lo
        } else {
            trace_lo.max(0)
        };
        let trace_span = trace_hi.saturating_sub(floor).max(1);
        let req_span = raw_end.saturating_sub(raw_start).max(1).min(trace_span);
        let max_start = trace_hi.saturating_sub(req_span);
        let clamped_start = raw_start.clamp(floor, max_start);
        let clamped_end = clamped_start
            .saturating_add(req_span)
            .min(trace_hi)
            .max(clamped_start.saturating_add(1));
        let pad = req_span.saturating_mul(3) / 4;
        let ws = clamped_start.saturating_sub(pad).max(floor);
        let we = clamped_end.saturating_add(pad).min(trace_hi);
        (ws, we.max(ws.saturating_add(1)))
    } else {
        let span = raw_end.saturating_sub(raw_start).max(1);
        let pad = span.saturating_mul(3) / 4;
        let ws = raw_start.saturating_sub(pad);
        let we = raw_end.saturating_add(pad);
        (ws, we.max(ws.saturating_add(1)))
    };

    let mut pool = StrPool::new();
    let mut tracks: Vec<BinaryTrack> = Vec::new();
    let mut slices: Vec<BinarySlice> = Vec::new();
    let mut scheds: Vec<BinarySched> = Vec::new();
    let mut states: Vec<BinaryThreadState> = Vec::new();
    let mut counters: Vec<BinaryCounterPoint> = Vec::new();
    let mut janks: Vec<BinaryJankMarker> = Vec::new();
    let mut flows: Vec<BinaryFlowEdge> = Vec::new();
    let mut flame_rects: Vec<BinaryFlameRect> = Vec::new();
    let mut total_track_count: u32 = 0;
    let mut total_content_height_px: f32 = 0.0;

    let target_upid_opt = filter.target_upid.filter(|&u| u > 0);
    let db_track_count: i64 = if filter.mode == VIEWPORT_MODE_FLAMEGRAPH {
        0
    } else {
        conn.query_row("SELECT COUNT(*) FROM track", [], |r| r.get(0))
            .unwrap_or(0)
    };
    let flame_sig = match flamegraph {
        Some(fg) if filter.mode == VIEWPORT_MODE_FLAMEGRAPH => (fg.nodes.len(), fg.total_value.to_bits()),
        _ => (0, 0),
    };
    let cache_key = ViewportCacheKey {
        trace_lo,
        trace_hi,
        db_track_count,
        mode: filter.mode,
        target_upid: target_upid_opt.unwrap_or(0),
    };
    let mut viewport_hash: u64 = 0;

    if filter.mode == VIEWPORT_MODE_FLAMEGRAPH {
        viewport_hash = compute_viewport_hash(
            filter.mode,
            target_upid_opt,
            0,
            win_start,
            win_end,
            filter.hide_empty_tracks,
            db_track_count,
            max_slices,
            flame_sig,
        );
        if let Ok(guard) = last_viewport_cache_store().lock() {
            if let Some(prev) = guard.get(&cache_key) {
                if prev.query_hash == viewport_hash && prev.bytes_len <= dst.len() {
                    return Ok(0);
                }
            }
        }
        // Flamegraph-only mode: skip ALL timeline SQL queries and pack compact rects (< 60 KB).
        if let Some(fg) = flamegraph {
            for n in fg.nodes.iter().take(MAX_FLAME_RECTS) {
                let (no, nl) = pool.intern(&n.name);
                flame_rects.push(BinaryFlameRect {
                    x_start: n.x_start,
                    x_width: n.x_width,
                    depth: n.depth,
                    flags: if n.matched_search { 1 } else { 0 },
                    name_offset: no,
                    name_len: nl,
                    color_rgba: if n.matched_search {
                        0xFFFDE047
                    } else {
                        hash_slice_color(&n.name)
                    },
                    value: n.cumulative_value,
                });
            }
        }
    } else {
        let mut track_idx_map: AHashMap<i64, u32> = AHashMap::new();
        let mut visible_track_ids: Vec<i64> = Vec::new();
        let mut visible_utids_set: AHashSet<i32> = AHashSet::new();

        // Stable, cached deterministic track ordering per `(trace, target_upid, hide_empty_tracks)` so
        // `total_track_count` and every track's Y-offset never oscillate across frames/pans.
        let eff_vp_h = if filter.viewport_height_px > 0.0 {
            filter.viewport_height_px
        } else {
            DEFAULT_VIEWPORT_HEIGHT_PX
        };
        let eff_trk_h = if filter.track_height_px > 0.0 {
            filter.track_height_px
        } else {
            DEFAULT_TRACK_HEIGHT_PX
        };
        let (ordered_tracks, active_cpus, has_logcat_virtual) = get_or_build_track_order(
            conn,
            trace_lo,
            trace_hi,
            target_upid_opt,
            filter.hide_empty_tracks,
            db_track_count,
        );

        total_track_count = ordered_tracks.len() as u32;
        total_content_height_px = total_track_count as f32 * eff_trk_h;

        // Clamp scroll_y strictly inside [0, max_scroll_y] so vertical overscroll never yields tracks=0.
        let max_scroll_y = (total_content_height_px - eff_vp_h).max(0.0);
        let eff_scroll_y = if filter.scroll_y.is_finite() {
            filter.scroll_y.clamp(0.0, max_scroll_y)
        } else {
            0.0
        };

        // Deduplicate unchanged viewport uploads cleanly before running heavy slice/sched SQL queries.
        let scroll_bucket = (eff_scroll_y / eff_trk_h.max(1.0)).floor() as i32;
        viewport_hash = compute_viewport_hash(
            filter.mode,
            target_upid_opt,
            scroll_bucket,
            win_start,
            win_end,
            filter.hide_empty_tracks,
            db_track_count,
            max_slices,
            flame_sig,
        );
        if let Ok(guard) = last_viewport_cache_store().lock() {
            if let Some(prev) = guard.get(&cache_key) {
                if prev.query_hash == viewport_hash && prev.bytes_len <= dst.len() {
                    return Ok(0);
                }
            }
        }

        // Vertical track culling window (1 viewport above + 2 viewports below, strictly capped at 60).
        let y_lo = (eff_scroll_y - eff_vp_h).max(0.0);
        let y_hi = eff_scroll_y + 2.0 * eff_vp_h;
        let first = (y_lo / eff_trk_h).floor().max(0.0) as usize;
        let last = (y_hi / eff_trk_h).ceil().max(first as f32) as usize;

        let mut selected_indices: Vec<usize> = Vec::with_capacity(MAX_VISIBLE_TRACKS);
        let mut selected_set: AHashSet<usize> = AHashSet::new();
        for (idx, tr) in ordered_tracks.iter().enumerate() {
            if tr.is_pinned && selected_indices.len() < MAX_VISIBLE_TRACKS {
                selected_indices.push(idx);
                selected_set.insert(idx);
            }
        }
        let end_idx = last.min(ordered_tracks.len().saturating_sub(1));
        if !ordered_tracks.is_empty() && first < ordered_tracks.len() {
            for idx in first..=end_idx {
                if selected_indices.len() >= MAX_VISIBLE_TRACKS {
                    break;
                }
                if selected_set.insert(idx) {
                    selected_indices.push(idx);
                }
            }
        }
        // Defensive fallback: never return 0 tracks when ordered_tracks is non-empty.
        if selected_indices.is_empty() && !ordered_tracks.is_empty() {
            let start_idx = ordered_tracks.len().saturating_sub(MAX_VISIBLE_TRACKS);
            for idx in start_idx..ordered_tracks.len() {
                selected_indices.push(idx);
            }
        }
        selected_indices.sort_unstable();

        for idx in selected_indices {
            let entry = &ordered_tracks[idx];
            let (no, nl) = pool.intern(&entry.name);
            let local_idx = tracks.len() as u32;
            track_idx_map.insert(entry.track_id, local_idx);
            if entry.track_id > 0 && entry.kind != 1 {
                visible_track_ids.push(entry.track_id);
            }
            if entry.utid > 0 {
                visible_utids_set.insert(entry.utid);
            }
            tracks.push(BinaryTrack {
                track_id: entry.track_id,
                name_offset: no,
                name_len: nl,
                kind: entry.kind,
                flags: entry.flags,
                upid: entry.upid,
                utid: entry.utid,
                world_index: idx as u32,
                y_offset: idx as f32 * eff_trk_h,
            });
        }

        let visible_utids: Vec<i32> = visible_utids_set.into_iter().collect();
        // Clamp slice lookback strictly to 10 seconds so corrupted outliers never widen B-Tree scans.
        let max_slice_dur = query_max_slice_dur(conn).min(MAX_SLICE_LOOKBACK_CAP_NS);
        let slice_lookback = win_start.saturating_sub(max_slice_dur);

        // Per-track fair slice budgeting via covering B-Tree `idx_slice_track_ts(track_id, ts, dur)`
        // guaranteeing minimum 32 slices/track up to `MAX_TIMELINE_SLICES` (6,000).
        let mut slice_ids_visible: AHashSet<i64> = AHashSet::new();
        {
            let total_cap = max_slices.clamp(1, MAX_TIMELINE_SLICES);
            if !visible_track_ids.is_empty() {
                let per_track_cap = (total_cap / visible_track_ids.len().max(1))
                    .max(MIN_SLICES_PER_TRACK) as i64;
                let mut stmt = conn.prepare(
                    "SELECT s.id, s.track_id, s.ts, s.dur, s.depth, s.name
                     FROM slice s
                     WHERE s.track_id = ?1
                       AND s.ts >= ?4 AND s.ts <= ?2
                       AND (s.ts + s.dur) >= ?3
                       AND COALESCE(s.is_incomplete, 0) = 0
                     ORDER BY s.dur DESC
                     LIMIT ?5",
                )?;
                for &tid in &visible_track_ids {
                    if slices.len() >= total_cap {
                        break;
                    }
                    let remaining = (total_cap - slices.len()) as i64;
                    let lim = per_track_cap.min(remaining);
                    if let Ok(mut rows) =
                        stmt.query(params![tid, win_end, win_start, slice_lookback, lim])
                    {
                        while let Ok(Some(r)) = rows.next() {
                            let _ = push_slice_row(
                                r,
                                &mut pool,
                                &mut track_idx_map,
                                &mut tracks,
                                &mut slice_ids_visible,
                                &mut slices,
                                eff_trk_h,
                            );
                        }
                    };
                }
            } else if target_upid_opt.is_none() && !has_logcat_virtual {
                let mut stmt = conn.prepare(
                    "SELECT s.id, s.track_id, s.ts, s.dur, s.depth, s.name
                     FROM slice s
                     WHERE s.ts >= ?4 AND s.ts <= ?2
                       AND (s.ts + s.dur) >= ?1
                       AND COALESCE(s.is_incomplete, 0) = 0
                     ORDER BY s.dur DESC
                     LIMIT ?3",
                )?;
                if let Ok(mut rows) =
                    stmt.query(params![win_start, win_end, total_cap as i64, slice_lookback])
                {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = push_slice_row(
                            r,
                            &mut pool,
                            &mut track_idx_map,
                            &mut tracks,
                            &mut slice_ids_visible,
                            &mut slices,
                            eff_trk_h,
                        );
                    }
                };
            }
        }

        // Fair per-CPU sched distribution across cached CPU cores inside [win_start, win_end].
        let mut cpu_ids: Vec<i32> = Vec::new();
        {
            if active_cpus.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT ts, dur, cpu, prio, utid
                     FROM sched
                     WHERE (ts + dur) >= ?1 AND ts <= ?2
                     LIMIT ?3",
                )?;
                if let Ok(mut rows) =
                    stmt.query(params![win_start, win_end, MAX_TIMELINE_SCHEDS as i64])
                {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = push_sched_row(r, &mut cpu_ids, &mut scheds);
                    }
                };
            } else {
                let per_cpu_cap = (MAX_TIMELINE_SCHEDS / active_cpus.len().max(1)).max(125) as i64;
                let mut stmt = conn.prepare(
                    "SELECT ts, dur, cpu, prio, utid
                     FROM sched
                     WHERE cpu = ?1 AND ts >= ?4 AND ts <= ?3 AND (ts + dur) >= ?2
                     ORDER BY ts ASC
                     LIMIT ?5",
                )?;
                let sched_lookback = win_start.saturating_sub(max_slice_dur);
                for &cpu in &active_cpus {
                    if scheds.len() >= MAX_TIMELINE_SCHEDS {
                        break;
                    }
                    let lim = per_cpu_cap.min((MAX_TIMELINE_SCHEDS - scheds.len()) as i64);
                    if let Ok(mut rows) =
                        stmt.query(params![cpu, win_start, win_end, sched_lookback, lim])
                    {
                        while let Ok(Some(r)) = rows.next() {
                            let _ = push_sched_row(r, &mut cpu_ids, &mut scheds);
                        }
                    };
                }
            }
        }

        // Thread states intersecting viewport (scoped to visible utids when present).
        if !visible_utids.is_empty() {
            let placeholders = build_in_placeholders(visible_utids.len(), 4);
            let sql = format!(
                "SELECT ts, dur, utid, state, io_wait
                 FROM thread_state
                 WHERE (ts + dur) >= ?1 AND ts <= ?2
                   AND dur > 0
                   AND utid IN ({placeholders})
                 ORDER BY ts ASC
                 LIMIT ?3"
            );
            let mut bound: Vec<Value> = Vec::with_capacity(3 + visible_utids.len());
            bound.push(Value::Integer(win_start));
            bound.push(Value::Integer(win_end));
            bound.push(Value::Integer(MAX_TIMELINE_STATES as i64));
            for &u in &visible_utids {
                bound.push(Value::Integer(u as i64));
            }
            let mut stmt = conn.prepare(&sql)?;
            if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(bound)) {
                while let Ok(Some(r)) = rows.next() {
                    let _ = push_state_row(r, &mut states);
                }
            };
        } else {
            let mut stmt = conn.prepare(
                "SELECT ts, dur, utid, state, io_wait
                 FROM thread_state
                 WHERE (ts + dur) >= ?1 AND ts <= ?2 AND dur > 0
                 ORDER BY ts ASC
                 LIMIT ?3",
            )?;
            if let Ok(mut rows) =
                stmt.query(params![win_start, win_end, MAX_TIMELINE_STATES as i64])
            {
                while let Ok(Some(r)) = rows.next() {
                    let _ = push_state_row(r, &mut states);
                }
            };
        }

        // Counter samples strictly for visible counter tracks (never mutates track order mid-frame).
        let visible_counter_ids: Vec<i64> = tracks
            .iter()
            .filter(|tr| tr.kind == 1 && tr.track_id > 0)
            .map(|tr| tr.track_id)
            .collect();
        if !visible_counter_ids.is_empty() {
            let per_ctr_cap =
                (MAX_TIMELINE_COUNTERS / visible_counter_ids.len().max(1)).max(40) as i64;
            let mut stmt = conn.prepare(
                "SELECT ts, value, track_id FROM counter
                 WHERE track_id = ?1 AND ts >= ?2 AND ts <= ?3
                 ORDER BY ts ASC
                 LIMIT ?4",
            )?;
            for &tid in &visible_counter_ids {
                if counters.len() >= MAX_TIMELINE_COUNTERS {
                    break;
                }
                let lim = per_ctr_cap.min((MAX_TIMELINE_COUNTERS - counters.len()) as i64);
                if let Ok(mut rows) = stmt.query(params![tid, win_start, win_end, lim]) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = push_counter_row(
                            r,
                            &mut pool,
                            &mut track_idx_map,
                            &mut tracks,
                            &mut counters,
                            eff_trk_h,
                        );
                    }
                };
            }
        }

        // FrameTimeline jank markers (always included regardless of scrollY; strictly isolated to `target_upid` when selected).
        if let Some(target_upid) = target_upid_opt {
            let mut stmt = conn.prepare(
                "SELECT ts, dur, pid, jank_type
                 FROM frame_timeline
                 WHERE is_expected = 0
                   AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)
                   AND ((jank_type & ~2049) != 0 OR present_type = 'DROPPED' OR (present_type = 'LATE' AND dur > 16666667))
                   AND upid = ?3
                   AND (ts + dur) >= ?1 AND ts <= ?2
                 LIMIT ?4",
            )?;
            if let Ok(mut rows) = stmt.query(params![
                win_start,
                win_end,
                target_upid,
                MAX_TIMELINE_JANKS as i64
            ]) {
                while let Ok(Some(r)) = rows.next() {
                    let _ = push_jank_row(r, &mut janks);
                }
            };
        } else {
            let mut stmt = conn.prepare(
                "SELECT ts, dur, pid, jank_type
                 FROM frame_timeline
                 WHERE is_expected = 0
                   AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)
                   AND ((jank_type & ~2049) != 0 OR present_type = 'DROPPED' OR (present_type = 'LATE' AND dur > 16666667))
                   AND (ts + dur) >= ?1 AND ts <= ?2
                 LIMIT ?3",
            )?;
            if let Ok(mut rows) =
                stmt.query(params![win_start, win_end, MAX_TIMELINE_JANKS as i64])
            {
                while let Ok(Some(r)) = rows.next() {
                    let _ = push_jank_row(r, &mut janks);
                }
            };
        }

        // Flow connectors intersecting visible slices.
        if !slice_ids_visible.is_empty() {
            let vis_vec: Vec<i64> = slice_ids_visible.iter().copied().take(500).collect();
            let placeholders = build_in_placeholders(vis_vec.len(), 1);
            let sql = format!(
                "SELECT flow_id, slice_out, slice_in FROM flow
                 WHERE slice_out IN ({placeholders}) OR slice_in IN ({placeholders})
                 LIMIT {MAX_TIMELINE_FLOWS}"
            );
            let mut bound: Vec<Value> = Vec::with_capacity(vis_vec.len());
            for &sid in &vis_vec {
                bound.push(Value::Integer(sid));
            }
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(bound)) {
                    while let Ok(Some(r)) = rows.next() {
                        if flows.len() >= MAX_TIMELINE_FLOWS {
                            break;
                        }
                        if let (Ok(fid), Ok(sout), Ok(sin)) = (r.get(0), r.get(1), r.get(2)) {
                            if slice_ids_visible.contains(&sout)
                                && slice_ids_visible.contains(&sin)
                            {
                                flows.push(BinaryFlowEdge {
                                    flow_id: fid,
                                    slice_out: sout,
                                    slice_in: sin,
                                });
                            }
                        }
                    }
                };
            }
        }

        // Populate virtual Android Logcat slices only when logcat is the sole cached track.
        if has_logcat_virtual {
            let sql = if target_upid_opt.is_some() {
                "SELECT id, ts, tag, msg FROM android_logs
                 WHERE upid = ?3 AND ts >= ?1 AND ts <= ?2
                 ORDER BY ts ASC LIMIT 1200"
            } else {
                "SELECT id, ts, tag, msg FROM android_logs
                 WHERE ts >= ?1 AND ts <= ?2
                 ORDER BY ts ASC LIMIT 1200"
            };
            if let Ok(mut stmt) = conn.prepare(sql) {
                let qres = if let Some(u) = target_upid_opt {
                    stmt.query(params![win_start, win_end, u])
                } else {
                    stmt.query(params![win_start, win_end])
                };
                if let Ok(mut rows) = qres {
                    while let Ok(Some(r)) = rows.next() {
                        let lid: i64 = r.get(0).unwrap_or(0);
                        let lts: i64 = r.get(1).unwrap_or(0);
                        let tag: String = r.get(2).unwrap_or_default();
                        let label = if tag.is_empty() {
                            String::from("log")
                        } else {
                            tag
                        };
                        let (no, nl) = pool.intern(&label);
                        slices.push(BinarySlice {
                            slice_id: lid,
                            track_index: 0,
                            depth: 0,
                            flags: 1,
                            ts_start_ns: lts,
                            dur_ns: 0,
                            name_offset: no,
                            name_len: nl,
                            color_rgba: hash_slice_color(&label),
                            reserved: 0,
                        });
                    }
                };
            }
        }
    }

    // Compute 8-byte aligned section offsets.
    let align8 = |v: usize| (v + 7) & !7;
    let mut cursor = align8(size_of::<ViewportHeader>());

    let track_offset = cursor;
    cursor = align8(cursor + tracks.len() * size_of::<BinaryTrack>());

    let slice_offset = cursor;
    cursor = align8(cursor + slices.len() * size_of::<BinarySlice>());

    let sched_offset = cursor;
    cursor = align8(cursor + scheds.len() * size_of::<BinarySched>());

    let state_offset = cursor;
    cursor = align8(cursor + states.len() * size_of::<BinaryThreadState>());

    let counter_offset = cursor;
    cursor = align8(cursor + counters.len() * size_of::<BinaryCounterPoint>());

    let jank_offset = cursor;
    cursor = align8(cursor + janks.len() * size_of::<BinaryJankMarker>());

    let flow_offset = cursor;
    cursor = align8(cursor + flows.len() * size_of::<BinaryFlowEdge>());

    let flame_offset = cursor;
    cursor = align8(cursor + flame_rects.len() * size_of::<BinaryFlameRect>());

    let string_pool_offset = cursor;
    let total_bytes = cursor + pool.buf.len();

    if total_bytes > dst.len() {
        return Err(EngineError::BufferTooSmall {
            needed: total_bytes,
            available: dst.len(),
        });
    }

    let header = ViewportHeader {
        magic: VIEWPORT_MAGIC,
        version: VIEWPORT_FORMAT_VERSION,
        total_bytes: total_bytes as u32,
        flags: if filter.mode == VIEWPORT_MODE_FLAMEGRAPH {
            1
        } else {
            0
        },
        ts_start_ns: win_start,
        ts_end_ns: win_end,
        track_offset: track_offset as u32,
        track_count: tracks.len() as u32,
        slice_offset: slice_offset as u32,
        slice_count: slices.len() as u32,
        sched_offset: sched_offset as u32,
        sched_count: scheds.len() as u32,
        state_offset: state_offset as u32,
        state_count: states.len() as u32,
        counter_offset: counter_offset as u32,
        counter_count: counters.len() as u32,
        jank_offset: jank_offset as u32,
        jank_count: janks.len() as u32,
        flow_offset: flow_offset as u32,
        flow_count: flows.len() as u32,
        flame_offset: flame_offset as u32,
        flame_count: flame_rects.len() as u32,
        string_pool_offset: string_pool_offset as u32,
        string_pool_bytes: pool.buf.len() as u32,
        total_track_count,
        total_content_height_px,
    };

    // Hash exact serialized payload sections (excluding uninitialized alignment gap bytes)
    // so identical viewport content is never re-uploaded to Vulkan.
    let mut content_hash = 0xCBF2_9CE4_8422_2325u64;
    content_hash = hash_pod(content_hash, &header);
    content_hash = hash_pod_slice(content_hash, &tracks);
    content_hash = hash_pod_slice(content_hash, &slices);
    content_hash = hash_pod_slice(content_hash, &scheds);
    content_hash = hash_pod_slice(content_hash, &states);
    content_hash = hash_pod_slice(content_hash, &counters);
    content_hash = hash_pod_slice(content_hash, &janks);
    content_hash = hash_pod_slice(content_hash, &flows);
    content_hash = hash_pod_slice(content_hash, &flame_rects);
    content_hash = fnv1a_update(content_hash, &pool.buf);

    if let Ok(mut guard) = last_viewport_cache_store().lock() {
        if let Some(prev) = guard.get(&cache_key) {
            if prev.bytes_len == total_bytes && prev.content_hash == content_hash {
                return Ok(0);
            }
        }
        if guard.len() > 16 {
            guard.clear();
        }
        guard.insert(
            cache_key,
            CachedViewportEntry {
                query_hash: viewport_hash,
                bytes_len: total_bytes,
                content_hash,
            },
        );
    }

    // Write header and sections cleanly as little-endian bytes.
    write_pod(&mut dst[..size_of::<ViewportHeader>()], &header);
    write_pod_slice(&mut dst[track_offset..], &tracks);
    write_pod_slice(&mut dst[slice_offset..], &slices);
    write_pod_slice(&mut dst[sched_offset..], &scheds);
    write_pod_slice(&mut dst[state_offset..], &states);
    write_pod_slice(&mut dst[counter_offset..], &counters);
    write_pod_slice(&mut dst[jank_offset..], &janks);
    write_pod_slice(&mut dst[flow_offset..], &flows);
    write_pod_slice(&mut dst[flame_offset..], &flame_rects);
    dst[string_pool_offset..string_pool_offset + pool.buf.len()].copy_from_slice(&pool.buf);

    Ok(total_bytes)
}

#[inline]
fn write_pod<T: Copy>(dst: &mut [u8], value: &T) {
    let sz = size_of::<T>();
    if dst.len() < sz {
        return;
    }
    // SAFETY: `T` is `#[repr(C)]` POD of fixed little-endian scalar fields.
    let src = unsafe { std::slice::from_raw_parts((value as *const T) as *const u8, sz) };
    dst[..sz].copy_from_slice(src);
}

#[inline]
fn write_pod_slice<T: Copy>(dst: &mut [u8], items: &[T]) {
    if items.is_empty() {
        return;
    }
    let byte_len = items.len() * size_of::<T>();
    if dst.len() < byte_len {
        return;
    }
    // SAFETY: `T` is `#[repr(C)]` POD; slice memory is valid and initialized for `byte_len`.
    let src = unsafe { std::slice::from_raw_parts(items.as_ptr() as *const u8, byte_len) };
    dst[..byte_len].copy_from_slice(src);
}
