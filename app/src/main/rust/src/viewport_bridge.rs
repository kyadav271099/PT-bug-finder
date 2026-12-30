//! Zero-copy binary viewport exporter packing visible tracks, slices, sched blocks,
//! thread states, counters, jank markers, flow edges, flamegraph rects, and a shared
//! UTF-8 string pool into a fixed little-endian layout for direct C++20 Vulkan upload.
//!
//! All structs use `#[repr(C)]` with explicit padding and compile-time size assertions
//! matching 1:1 with C++20 `static_assert(sizeof(...))` declarations.

use std::mem::size_of;

use ahash::{AHashMap, AHashSet};
use rusqlite::{params, types::Value, Connection};

use crate::db::{query_max_slice_dur, query_table_bounds};
use crate::models::{EngineError, EngineResult, FlamegraphResult, MIN_VALID_TRACE_TS_NS};

pub const VIEWPORT_MAGIC: u32 = 0x5054_4246; // "PTBF"
pub const VIEWPORT_FORMAT_VERSION: u32 = 1;
const MAX_VISIBLE_TRACKS: usize = 60;
const MAX_TIMELINE_SLICES: usize = 3_200;
const MAX_TIMELINE_SCHEDS: usize = 1_200;
const MAX_TIMELINE_STATES: usize = 1_000;
const MAX_TIMELINE_COUNTERS: usize = 1_000;
const MAX_TIMELINE_JANKS: usize = 600;
const MAX_TIMELINE_FLOWS: usize = 300;
const MAX_FLAME_RECTS: usize = 1_400;
const DEFAULT_TRACK_HEIGHT_PX: f32 = 42.0;
const DEFAULT_VIEWPORT_HEIGHT_PX: f32 = 1_400.0;

pub const VIEWPORT_MODE_TIMELINE: u8 = 0;
pub const VIEWPORT_MODE_FLAMEGRAPH: u8 = 1;

/// Optional culling parameters passed from `nativePopulateViewportBuffer`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewportFilter {
    pub mode: u8, // 0 = TIMELINE, 1 = FLAMEGRAPH
    pub target_upid: Option<i64>,
    pub scroll_y: f32,
    pub viewport_height_px: f32,
    pub track_height_px: f32,
}

/// Fixed 104-byte header located at byte offset 0 of the output `DirectByteBuffer`.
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
const _: [(); 104] = [(); size_of::<ViewportHeader>()];
const _: [(); 32] = [(); size_of::<BinaryTrack>()];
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

    // 2.5x horizontal overscan (0.75x span padding on each side), clamped inside valid trace bounds.
    let span = raw_end.saturating_sub(raw_start).max(1);
    let pad = span.saturating_mul(3) / 4;
    let mut win_start = raw_start.saturating_sub(pad);
    let mut win_end = raw_end.saturating_add(pad);
    if trace_hi > trace_lo {
        let floor = if trace_lo > MIN_VALID_TRACE_TS_NS {
            trace_lo
        } else {
            trace_lo.max(0)
        };
        if win_start < floor {
            win_start = floor;
        }
        if win_end > trace_hi {
            win_end = trace_hi;
        }
        if win_end <= win_start {
            win_start = raw_start.max(floor);
            win_end = raw_end.min(trace_hi).max(win_start.saturating_add(1));
        }
    }

    let mut pool = StrPool::new();
    let mut tracks: Vec<BinaryTrack> = Vec::new();
    let mut slices: Vec<BinarySlice> = Vec::new();
    let mut scheds: Vec<BinarySched> = Vec::new();
    let mut states: Vec<BinaryThreadState> = Vec::new();
    let mut counters: Vec<BinaryCounterPoint> = Vec::new();
    let mut janks: Vec<BinaryJankMarker> = Vec::new();
    let mut flows: Vec<BinaryFlowEdge> = Vec::new();
    let mut flame_rects: Vec<BinaryFlameRect> = Vec::new();

    if filter.mode == VIEWPORT_MODE_FLAMEGRAPH {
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

        // Vertical track culling window (1 viewport above + 2 viewports below, strictly capped at 60).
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
        let y_lo = (filter.scroll_y - eff_vp_h).max(0.0);
        let y_hi = filter.scroll_y + 2.0 * eff_vp_h;
        let first = (y_lo / eff_trk_h).floor().max(0.0) as usize;
        let last = (y_hi / eff_trk_h).ceil().max(first as f32) as usize;
        let track_limit = last
            .saturating_sub(first)
            .saturating_add(1)
            .clamp(1, MAX_VISIBLE_TRACKS) as i64;
        let track_offset_rows = first as i64;

        {
            let mut collect_track = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
                let tid: i64 = r.get(0)?;
                let name: String = r.get(1)?;
                let ttype: String = r.get(2)?;
                let upid: i32 = r.get(3)?;
                let utid: i32 = r.get(4)?;
                let (no, nl) = pool.intern(&name);
                let kind = match ttype.as_str() {
                    "counter" => 1,
                    "async" => 2,
                    _ => 0,
                };
                track_idx_map.insert(tid, tracks.len() as u32);
                visible_track_ids.push(tid);
                if utid > 0 {
                    visible_utids_set.insert(utid);
                }
                tracks.push(BinaryTrack {
                    track_id: tid,
                    name_offset: no,
                    name_len: nl,
                    kind,
                    flags: 0,
                    upid,
                    utid,
                });
                Ok(())
            };

            if let Some(target_upid) = filter.target_upid.filter(|&u| u > 0) {
                let mut stmt = conn.prepare(
                    "SELECT tr.id, tr.name, tr.track_type, COALESCE(tr.upid, 0), COALESCE(tr.utid, 0)
                     FROM track tr
                     LEFT JOIN thread t ON t.utid = tr.utid
                     WHERE tr.upid = ?1 OR tr.upid IS NULL OR tr.upid = 0
                     ORDER BY
                       CASE
                         WHEN tr.upid = ?1 AND tr.track_type = 'thread' AND (COALESCE(t.is_main_thread, 0) = 1 OR tr.name LIKE '%RenderThread%') THEN 0
                         WHEN tr.upid = ?1 AND tr.track_type IN ('thread', 'async') THEN 1
                         WHEN tr.upid = ?1 AND tr.track_type = 'counter' THEN 2
                         WHEN tr.track_type = 'counter' THEN 3
                         ELSE 4
                       END,
                       tr.id ASC
                     LIMIT ?2 OFFSET ?3",
                )?;
                if let Ok(mut rows) = stmt.query(params![target_upid, track_limit, track_offset_rows]) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = collect_track(r);
                    }
                };
            } else {
                let mut stmt = conn.prepare(
                    "SELECT tr.id, tr.name, tr.track_type, COALESCE(tr.upid, 0), COALESCE(tr.utid, 0)
                     FROM track tr
                     LEFT JOIN thread t ON t.utid = tr.utid
                     ORDER BY
                       CASE
                         WHEN COALESCE(tr.upid, 0) > 0 AND tr.track_type = 'thread' AND (COALESCE(t.is_main_thread, 0) = 1 OR tr.name LIKE '%RenderThread%') THEN 0
                         WHEN COALESCE(tr.upid, 0) > 0 AND tr.track_type IN ('thread', 'async') THEN 1
                         WHEN tr.track_type = 'counter' THEN 2
                         ELSE 3
                       END,
                       tr.id ASC
                     LIMIT ?1 OFFSET ?2",
                )?;
                if let Ok(mut rows) = stmt.query(params![track_limit, track_offset_rows]) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = collect_track(r);
                    }
                };
            }
        }

        let visible_utids: Vec<i32> = visible_utids_set.into_iter().collect();
        let max_slice_dur = query_max_slice_dur(conn);
        let slice_lookback = win_start.saturating_sub(max_slice_dur);

        // Lean covering B-Tree slice lookup via `idx_slice_track_ts(track_id, ts, dur)`.
        let mut slice_ids_visible: AHashSet<i64> = AHashSet::new();
        {
            let cap = max_slices.clamp(1, MAX_TIMELINE_SLICES) as i64;
            let mut handle_slice_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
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
            };

            if !visible_track_ids.is_empty() {
                let placeholders = build_in_placeholders(visible_track_ids.len(), 5);
                let sql = format!(
                    "SELECT s.id, s.track_id, s.ts, s.dur, s.depth, s.name
                     FROM slice s
                     WHERE s.track_id IN ({placeholders})
                       AND s.ts >= ?4 AND s.ts <= ?2
                       AND (s.ts + s.dur) >= ?1
                     ORDER BY s.dur DESC
                     LIMIT ?3"
                );
                let mut bound: Vec<Value> = Vec::with_capacity(4 + visible_track_ids.len());
                bound.push(Value::Integer(win_start));
                bound.push(Value::Integer(win_end));
                bound.push(Value::Integer(cap));
                bound.push(Value::Integer(slice_lookback));
                for &tid in &visible_track_ids {
                    bound.push(Value::Integer(tid));
                }
                let mut stmt = conn.prepare(&sql)?;
                if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(bound)) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_slice_row(r);
                    }
                };
            } else {
                let mut stmt = conn.prepare(
                    "SELECT s.id, s.track_id, s.ts, s.dur, s.depth, s.name
                     FROM slice s
                     WHERE s.ts >= ?4 AND s.ts <= ?2 AND (s.ts + s.dur) >= ?1
                     ORDER BY s.dur DESC
                     LIMIT ?3",
                )?;
                if let Ok(mut rows) = stmt.query(params![win_start, win_end, cap, slice_lookback]) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_slice_row(r);
                    }
                };
            }
        }

        // CPU sched intervals intersecting viewport (with automatic global fallback so scheds > 0).
        let mut cpu_ids: Vec<i32> = Vec::new();
        {
            let mut handle_sched = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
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
            };

            if filter.target_upid.is_some() && !visible_utids.is_empty() {
                let placeholders = build_in_placeholders(visible_utids.len(), 4);
                let sql = format!(
                    "SELECT ts, dur, cpu, prio, utid
                     FROM sched
                     WHERE (ts + dur) >= ?1 AND ts <= ?2
                       AND utid IN ({placeholders})
                     LIMIT ?3"
                );
                let mut bound: Vec<Value> = Vec::with_capacity(3 + visible_utids.len());
                bound.push(Value::Integer(win_start));
                bound.push(Value::Integer(win_end));
                bound.push(Value::Integer(MAX_TIMELINE_SCHEDS as i64));
                for &u in &visible_utids {
                    bound.push(Value::Integer(u as i64));
                }
                let mut stmt = conn.prepare(&sql)?;
                if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(bound)) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_sched(r);
                    }
                };
            }
            if scheds.is_empty() {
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
                        let _ = handle_sched(r);
                    }
                };
            }
        }

        // Thread states intersecting viewport (scoped to visible utids when present).
        {
            let mut handle_state = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
                let st_str: String = r.get(3)?;
                let code = match st_str.as_str() {
                    "Running" => 0,
                    "R" => 1,
                    "S" => 2,
                    "D" => 3,
                    "T" => 4,
                    "X" => 5,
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
            };

            if !visible_utids.is_empty() {
                let placeholders = build_in_placeholders(visible_utids.len(), 4);
                let sql = format!(
                    "SELECT ts, dur, utid, state, io_wait
                     FROM thread_state
                     WHERE (ts + dur) >= ?1 AND ts <= ?2
                       AND utid IN ({placeholders})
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
                        let _ = handle_state(r);
                    }
                };
            } else {
                let mut stmt = conn.prepare(
                    "SELECT ts, dur, utid, state, io_wait
                     FROM thread_state
                     WHERE (ts + dur) >= ?1 AND ts <= ?2
                     LIMIT ?3",
                )?;
                if let Ok(mut rows) =
                    stmt.query(params![win_start, win_end, MAX_TIMELINE_STATES as i64])
                {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_state(r);
                    }
                };
            }
        }

        // Counter samples intersecting viewport (scoped to visible tracks when present).
        {
            let mut handle_counter = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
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
            };

            if !visible_track_ids.is_empty() {
                let placeholders = build_in_placeholders(visible_track_ids.len(), 4);
                let sql = format!(
                    "SELECT ts, value, track_id FROM counter
                     WHERE ts >= ?1 AND ts <= ?2
                       AND track_id IN ({placeholders})
                     LIMIT ?3"
                );
                let mut bound: Vec<Value> = Vec::with_capacity(3 + visible_track_ids.len());
                bound.push(Value::Integer(win_start));
                bound.push(Value::Integer(win_end));
                bound.push(Value::Integer(MAX_TIMELINE_COUNTERS as i64));
                for &tid in &visible_track_ids {
                    bound.push(Value::Integer(tid));
                }
                let mut stmt = conn.prepare(&sql)?;
                if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(bound)) {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_counter(r);
                    }
                };
            } else {
                let mut stmt = conn.prepare(
                    "SELECT ts, value, track_id FROM counter
                     WHERE ts >= ?1 AND ts <= ?2
                     LIMIT ?3",
                )?;
                if let Ok(mut rows) =
                    stmt.query(params![win_start, win_end, MAX_TIMELINE_COUNTERS as i64])
                {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_counter(r);
                    }
                };
            }
        }

        // FrameTimeline jank markers (includes late / >16.6ms frames, falls back to global display janks).
        {
            let mut handle_jank = |r: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
                let mask: u32 = r.get::<_, i32>(3)? as u32;
                janks.push(BinaryJankMarker {
                    ts_start_ns: r.get(0)?,
                    dur_ns: r.get(1)?,
                    pid: r.get(2)?,
                    jank_mask: mask,
                    color_rgba: if (mask & 8) != 0 {
                        0xFFEF4444
                    } else {
                        0xFFF59E0B
                    },
                    reserved: 0,
                });
                Ok(())
            };

            if let Some(target_upid) = filter.target_upid.filter(|&u| u > 0) {
                let mut stmt = conn.prepare(
                    "SELECT ts, dur, pid, jank_type
                     FROM frame_timeline
                     WHERE is_expected = 0
                       AND (jank_type != 0 OR on_time_finish = 0 OR dur > 16666667)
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
                        let _ = handle_jank(r);
                    }
                };
            }
            if janks.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT ts, dur, pid, jank_type
                     FROM frame_timeline
                     WHERE is_expected = 0
                       AND (jank_type != 0 OR on_time_finish = 0 OR dur > 16666667)
                       AND (ts + dur) >= ?1 AND ts <= ?2
                     LIMIT ?3",
                )?;
                if let Ok(mut rows) =
                    stmt.query(params![win_start, win_end, MAX_TIMELINE_JANKS as i64])
                {
                    while let Ok(Some(r)) = rows.next() {
                        let _ = handle_jank(r);
                    }
                };
            }
        }

        // Flow connectors restricted strictly to visible slices.
        if !slice_ids_visible.is_empty() {
            let mut stmt = conn.prepare("SELECT flow_id, slice_out, slice_in FROM flow LIMIT 50000")?;
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(r)) = rows.next() {
                    if flows.len() >= MAX_TIMELINE_FLOWS {
                        break;
                    }
                    if let (Ok(fid), Ok(sout), Ok(sin)) = (r.get(0), r.get(1), r.get(2)) {
                        if slice_ids_visible.contains(&sout) && slice_ids_visible.contains(&sin) {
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

        // Synthesize virtual CPU / FrameTimeline / Logcat tracks when explicit tracks are absent.
        if !cpu_ids.is_empty() && tracks.is_empty() {
            cpu_ids.sort_unstable();
            for cpu in cpu_ids {
                let (no, nl) = pool.intern(&format!("CPU {cpu}"));
                tracks.push(BinaryTrack {
                    track_id: -(1000 + cpu as i64),
                    name_offset: no,
                    name_len: nl,
                    kind: 2,
                    flags: 1,
                    upid: 0,
                    utid: 0,
                });
            }
        }
        if tracks.is_empty() && !janks.is_empty() {
            let (no, nl) = pool.intern("FrameTimeline");
            tracks.push(BinaryTrack {
                track_id: -2000,
                name_offset: no,
                name_len: nl,
                kind: 2,
                flags: 1,
                upid: 0,
                utid: 0,
            });
        }
        if tracks.is_empty() {
            let log_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM android_logs", [], |r| r.get(0))
                .unwrap_or(0);
            if log_count > 0 {
                let (no, nl) = pool.intern("Android Logcat");
                tracks.push(BinaryTrack {
                    track_id: -3000,
                    name_offset: no,
                    name_len: nl,
                    kind: 2,
                    flags: 1,
                    upid: 0,
                    utid: 0,
                });
                let mut stmt = conn.prepare(
                    "SELECT id, ts, tag, msg FROM android_logs
                     WHERE ts >= ?1 AND ts <= ?2
                     ORDER BY ts ASC LIMIT 1200",
                )?;
                if let Ok(mut rows) = stmt.query(params![win_start, win_end]) {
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
    };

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
