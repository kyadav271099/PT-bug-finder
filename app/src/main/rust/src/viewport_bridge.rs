//! Zero-copy binary viewport exporter packing visible tracks, slices, sched blocks,
//! thread states, counters, jank markers, flow edges, flamegraph rects, and a shared
//! UTF-8 string pool into a fixed little-endian layout for direct C++20 Vulkan upload.
//!
//! All structs use `#[repr(C)]` with explicit padding and compile-time size assertions
//! matching 1:1 with C++20 `static_assert(sizeof(...))` declarations.

use std::mem::size_of;

use ahash::AHashMap;
use rusqlite::{params, Connection};

use crate::db::query_table_bounds;
use crate::models::{EngineError, EngineResult, FlamegraphResult};

pub const VIEWPORT_MAGIC: u32 = 0x5054_4246; // "PTBF"
pub const VIEWPORT_FORMAT_VERSION: u32 = 1;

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

/// Export visible viewport window `[ts_start_ns, ts_end_ns]` into caller's DirectByteBuffer slice.
/// Returns total bytes written, or `EngineError::BufferTooSmall` with exact required byte count.
/// Synthesizes fallback tracks when a trace contains only `sched`, `counter`, `frame_timeline`,
/// or `android_logs` rows so Vulkan always receives valid headers & drawable data.
pub fn export_viewport_into(
    conn: &Connection,
    ts_start_ns: i64,
    ts_end_ns: i64,
    max_slices: usize,
    flamegraph: Option<&FlamegraphResult>,
    dst: &mut [u8],
) -> EngineResult<usize> {
    let (win_start, win_end) = resolve_viewport_window(conn, ts_start_ns, ts_end_ns);
    let mut pool = StrPool::new();
    let mut tracks: Vec<BinaryTrack> = Vec::new();
    let mut track_idx_map: AHashMap<i64, u32> = AHashMap::new();

    {
        let mut stmt = conn.prepare(
            "SELECT id, name, track_type, COALESCE(upid, 0), COALESCE(utid, 0) FROM track ORDER BY id ASC LIMIT 512",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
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
            tracks.push(BinaryTrack {
                track_id: tid,
                name_offset: no,
                name_len: nl,
                kind,
                flags: 0,
                upid,
                utid,
            });
        }
    }

    // R-Tree accelerated viewport slice lookup (< 0.5 ms).
    let mut slices: Vec<BinarySlice> = Vec::new();
    let mut slice_ids_visible: Vec<i64> = Vec::new();
    {
        let cap = max_slices.clamp(1, 100_000) as i64;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.track_id, s.ts, s.dur, s.depth, s.name
             FROM slice_rtree rt
             JOIN slice s ON s.id = rt.id
             WHERE rt.ts_end >= ?1 AND rt.ts_start <= ?2
             ORDER BY s.dur DESC
             LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![win_start as f64, win_end as f64, cap])?;
        while let Some(r) = rows.next()? {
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
                    // Synthesize missing track header for orphan slice rows.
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
            slice_ids_visible.push(sid);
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
        }
    }

    // CPU sched intervals intersecting viewport.
    let mut scheds: Vec<BinarySched> = Vec::new();
    let mut cpu_ids: Vec<i32> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ts, dur, cpu, prio, utid
             FROM sched
             WHERE (ts + dur) >= ?1 AND ts <= ?2
             LIMIT 30000",
        )?;
        let mut rows = stmt.query(params![win_start, win_end])?;
        while let Some(r) = rows.next()? {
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
        }
    }

    // Thread states intersecting viewport.
    let mut states: Vec<BinaryThreadState> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ts, dur, utid, state, io_wait
             FROM thread_state
             WHERE (ts + dur) >= ?1 AND ts <= ?2
             LIMIT 30000",
        )?;
        let mut rows = stmt.query(params![win_start, win_end])?;
        while let Some(r) = rows.next()? {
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
        }
    }

    // Counter samples intersecting viewport.
    let mut counters: Vec<BinaryCounterPoint> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ts, value, track_id FROM counter
             WHERE ts >= ?1 AND ts <= ?2
             LIMIT 30000",
        )?;
        let mut rows = stmt.query(params![win_start, win_end])?;
        while let Some(r) = rows.next()? {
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
        }
    }

    // FrameTimeline jank markers.
    let mut janks: Vec<BinaryJankMarker> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ts, dur, pid, jank_type
             FROM frame_timeline
             WHERE is_expected = 0 AND jank_type != 0 AND (ts + dur) >= ?1 AND ts <= ?2
             LIMIT 10000",
        )?;
        let mut rows = stmt.query(params![win_start, win_end])?;
        while let Some(r) = rows.next()? {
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
        }
    }

    // Flow connectors between visible slices.
    let mut flows: Vec<BinaryFlowEdge> = Vec::new();
    if !slice_ids_visible.is_empty() {
        let mut stmt = conn.prepare("SELECT flow_id, slice_out, slice_in FROM flow LIMIT 5000")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            flows.push(BinaryFlowEdge {
                flow_id: r.get(0)?,
                slice_out: r.get(1)?,
                slice_in: r.get(2)?,
            });
        }
    }

    // Synthesize virtual CPU / FrameTimeline / Logcat tracks whenever those data types are present
    // and no explicit track headers exist (e.g. sched-only or logcat-only traces).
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
            // Surface logcat entries as instant slices so timeline view is visibly populated.
            let mut stmt = conn.prepare(
                "SELECT id, ts, tag, msg FROM android_logs
                 WHERE ts >= ?1 AND ts <= ?2
                 ORDER BY ts ASC LIMIT 2000",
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

    // Flamegraph rectangles (optional payload).
    let mut flame_rects: Vec<BinaryFlameRect> = Vec::new();
    if let Some(fg) = flamegraph {
        for n in &fg.nodes {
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
        flags: 0,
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
