//! Streaming Perfetto protobuf packet decoder supporting InternedData per
//! `trusted_packet_sequence_id`, CompressedPackets, ftrace, TrackEvent, ProcessTree,
//! ProcessStats, SysStats, AndroidLogPacket, FrameTimelineEvent, ProfilePacket,
//! HeapGraph, ClockSnapshot, and TraceStats.

use std::io::Read;

use ahash::AHashMap;
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};

use crate::db::IngestSink;
use crate::models::{
    clean_proto_str, decode_jank_type_label, is_effective_frame_jank, is_kernel_thread_name,
    is_non_animating_only, is_real_jank_type,
    AndroidLogRecord, ArgRecord, BinderTxnRecord, CallstackSampleRecord, CounterRecord,
    EngineError, EngineResult, FlowRecord, FrameTimelineRecord, HeapGraphObjectRecord,
    HeapGraphReferenceRecord, PackageRecord, ParseProgress, SchedRecord, SliceRecord,
    ThreadStateKind, ThreadStateRecord, MIN_VALID_TRACE_TS_NS, THREAD_NAME_PRIO_PROC_TREE,
    THREAD_NAME_PRIO_SCHED_SWITCH, THREAD_NAME_PRIO_TRACK_DESC, THREAD_NAME_PRIO_WAKING,
};
use crate::parser::proto_wire::{
    decode_packed_i32s, decode_packed_i64s, decode_packed_u32s, decode_packed_varints, ProtoReader,
    WireType,
};

const MAX_COMPRESSED_DEPTH: u8 = 4;
const MAX_PENDING_SLICE_EVENTS: usize = 150_000;
const MAX_PENDING_ASYNC_EVENTS: usize = 150_000;
const MAX_PENDING_SCHED_EVENTS: usize = 150_000;
const EMERGENCY_PENDING_CAP: usize = 600_000;
const STAGING_SHRINK_CAP: usize = 16_384;
const WATERMARK_NS: i64 = 10_000_000_000;
const EMERGENCY_WATERMARK_NS: i64 = 1_000_000_000;
const STALE_UI_SLICE_MAX_NS: i64 = 15_000_000_000;
const MAX_INTERMEDIATE_SPAN_NS: i64 = 86_400_000_000_000;

/// Returns true for UI/frame/input slices that must never remain falsely open across seconds
/// of idle gaps or reopened frames without closing their predecessor.
#[inline]
fn is_guarded_ui_slice_name(name: &str) -> bool {
    name.contains("Choreographer#doFrame")
        || name.contains("traversal")
        || name.starts_with("draw-")
        || name.contains("measureAndLayout")
        || name.contains("Recomposer:")
        || name == "input"
        || name.starts_with("input")
        || name.contains("InputConsumer")
}

/// Returns true for Linux kernel threads or system/vendor daemons (e.g. `fas_looper`,
/// `sensors.*`, `rcu*`, `kworker/*`) that must never be attributed to user Android apps.
#[inline]
pub fn is_foreign_daemon_thread(name: &str) -> bool {
    if is_kernel_thread_name(name) {
        return true;
    }
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "fas_looper"
        || lower.starts_with("fas_looper")
        || lower == "sensors"
        || lower.starts_with("sensors.")
        || lower.starts_with("sensors@")
        || lower.starts_with("sensors_")
}

const SLICE_KIND_END: u8 = 0;
const SLICE_KIND_BEGIN: u8 = 1;
const SLICE_KIND_INSTANT: u8 = 2;

const SCHED_KIND_WAKING: u8 = 0;
const SCHED_KIND_SWITCH: u8 = 1;

#[inline]
fn hash_cookie(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

struct PendingSliceEvent {
    track_id: i64,
    ts: i64,
    seq_order: u64,
    slice_id: i64,
    arg_set_id: i64, // -1 = None
    utid: i64,       // -1 = None
    upid: i64,       // -1 = None
    name_id: u32,
    category_id: u32,
    kind: u8, // 0 = End, 1 = Begin, 2 = Instant
}

struct PendingAsyncEvent {
    track_id: i64,
    cookie_hash: u64,
    ts: i64,
    utid: i64,
    upid: i64,
    name_id: u32,
    category_id: u32,
    is_start: u8, // 0 = F (end), 1 = S (start)
}

struct PendingSchedEvent {
    ts: i64,
    prev_utid: i64, // waker_utid for Waking, prev_utid for Switch (0 if absent)
    next_utid: i64, // wakee_utid for Waking, next_utid for Switch (0 if absent)
    prev_state: u64,
    cpu: i32,
    prio: i32,
    kind: u8, // 0 = Waking, 1 = Switch
}

#[derive(Default)]
struct InternedFrame {
    func_name_id: u64,
    mapping_id: u64,
}

#[derive(Default)]
struct SequenceInternState {
    event_categories: AHashMap<u64, String>,
    event_names: AHashMap<u64, String>,
    debug_annotation_names: AHashMap<u64, String>,
    function_names: AHashMap<u64, String>,
    mapping_paths: AHashMap<u64, String>,
    frames: AHashMap<u64, InternedFrame>,
    callstacks: AHashMap<u64, Vec<u64>>,
}

#[derive(Clone)]
struct OpenSlice {
    id: i64,
    track_id: i64,
    ts: i64,
    depth: i32,
    name_id: u32,
    category_id: u32,
    arg_set_id: Option<i64>,
    parent_id: Option<i64>,
    utid: Option<i64>,
    upid: Option<i64>,
    child_dur_sum: i64,
}

struct PendingBinder {
    debug_id: i64,
    ts: i64,
    client_utid: i64,
    client_upid: i64,
    server_pid: i32,
    server_tid: i32,
    code: i32,
    flags: i32,
    is_reply: bool,
}

struct PendingSched {
    ts: i64,
    utid: i64,
    prio: i32,
}

struct PendingThreadState {
    ts: i64,
    state: ThreadStateKind,
    io_wait: i8,
    waker_utid: Option<i64>,
}

struct PendingFrameEvent {
    ts: i64,
    pid: i32,
    layer_name: String,
    display_frame_token: i64,
    surface_frame_token: i64,
    is_expected: bool,
    is_display_frame: bool,
    present_type: String,
    jank_type: i32,
    on_time_finish: bool,
    gpu_composition: bool,
}

#[derive(Default)]
struct HeapGraphScratch {
    types: AHashMap<u64, String>,
    field_names: AHashMap<u64, String>,
    roots: AHashMap<u64, String>,
}

#[derive(Default)]
struct ProfileScratch {
    strings: AHashMap<u64, String>,
    frames: AHashMap<u64, u64>,
    callstacks: AHashMap<u64, Vec<u64>>,
}

pub struct PerfettoDecoder {
    intern_by_seq: AHashMap<u32, SequenceInternState>,
    slice_stacks: AHashMap<i64, Vec<OpenSlice>>,
    async_stacks: AHashMap<(i64, u64), Vec<OpenSlice>>,
    pending_slice_events: Vec<PendingSliceEvent>,
    pending_async_events: Vec<PendingAsyncEvent>,
    pending_sched_events: Vec<PendingSchedEvent>,
    max_seen_slice_ts: i64,
    max_seen_async_ts: i64,
    max_seen_sched_ts: i64,
    next_slice_seq: u64,
    next_slice_flush_at: usize,
    next_async_flush_at: usize,
    next_sched_flush_at: usize,
    open_flows: AHashMap<i64, i64>,
    active_sched: AHashMap<i32, PendingSched>,
    active_state: AHashMap<i64, PendingThreadState>,
    pending_wakers: AHashMap<i64, i64>,
    pending_binders: AHashMap<i64, PendingBinder>,
    pending_frames: AHashMap<i64, PendingFrameEvent>,
    track_uuid_to_id: AHashMap<u64, i64>,
    track_uuid_owner: AHashMap<u64, (Option<i64>, Option<i64>)>,
    heap_scratch: AHashMap<i32, HeapGraphScratch>,
    profile_scratch: ProfileScratch,
    clock_offset_ns: i64,
    pub packets_lost: i64,
    pub packets_decoded: u64,
    pub compressed_packets_inflated: u64,
    malformed_packets_skipped: u64,
    compact_switch_decoded: u64,
    legacy_switch_decoded: u64,
    last_packet_ts: i64,
    /// Single-slot inline fast-path caches bypassing hash map lookups on consecutive events.
    last_sched_tid: i32,
    last_sched_utid: i64,
    last_atrace_key: (i32, i32),
    last_atrace_val: (i64, i64, i64),
    last_track_uuid: u64,
    last_track_id: i64,
    last_track_owner: (Option<i64>, Option<i64>),
}

impl Default for PerfettoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfettoDecoder {
    pub fn new() -> Self {
        Self {
            intern_by_seq: AHashMap::new(),
            slice_stacks: AHashMap::new(),
            async_stacks: AHashMap::new(),
            pending_slice_events: Vec::new(),
            pending_async_events: Vec::new(),
            pending_sched_events: Vec::new(),
            max_seen_slice_ts: 0,
            max_seen_async_ts: 0,
            max_seen_sched_ts: 0,
            next_slice_seq: 0,
            next_slice_flush_at: MAX_PENDING_SLICE_EVENTS,
            next_async_flush_at: MAX_PENDING_ASYNC_EVENTS,
            next_sched_flush_at: MAX_PENDING_SCHED_EVENTS,
            open_flows: AHashMap::new(),
            active_sched: AHashMap::new(),
            active_state: AHashMap::new(),
            pending_wakers: AHashMap::new(),
            pending_binders: AHashMap::new(),
            pending_frames: AHashMap::new(),
            track_uuid_to_id: AHashMap::new(),
            track_uuid_owner: AHashMap::new(),
            heap_scratch: AHashMap::new(),
            profile_scratch: ProfileScratch::default(),
            clock_offset_ns: 0,
            packets_lost: 0,
            packets_decoded: 0,
            compressed_packets_inflated: 0,
            malformed_packets_skipped: 0,
            compact_switch_decoded: 0,
            legacy_switch_decoded: 0,
            last_packet_ts: 0,
            last_sched_tid: 0,
            last_sched_utid: 0,
            last_atrace_key: (0, 0),
            last_atrace_val: (0, 0, 0),
            last_track_uuid: 0,
            last_track_id: 0,
            last_track_owner: (None, None),
        }
    }

    pub fn decode_packet(
        &mut self,
        packet_bytes: &[u8],
        sink: &mut IngestSink<'_>,
        progress: &ParseProgress,
    ) -> EngineResult<()> {
        self.decode_packet_inner(packet_bytes, sink, progress, 0)
    }

    fn decode_packet_inner(
        &mut self,
        packet_bytes: &[u8],
        sink: &mut IngestSink<'_>,
        progress: &ParseProgress,
        comp_depth: u8,
    ) -> EngineResult<()> {
        let mut reader = ProtoReader::new(packet_bytes);
        let mut packet_ts: Option<i64> = None;
        let mut seq_id: u32 = 0;
        let mut seq_flags: u32 = 0;

        let mut ftrace_buf: Option<&[u8]> = None;
        let mut proc_tree_buf: Option<&[u8]> = None;
        let mut proc_stats_buf: Option<&[u8]> = None;
        let mut sys_stats_buf: Option<&[u8]> = None;
        let mut clock_buf: Option<&[u8]> = None;
        let mut intern_buf: Option<&[u8]> = None;
        let mut track_desc_buf: Option<&[u8]> = None;
        let mut track_ev_buf: Option<&[u8]> = None;
        let mut packages_buf: Option<&[u8]> = None;
        let mut log_buf: Option<&[u8]> = None;
        let mut frame_buf: Option<&[u8]> = None;
        let mut profile_buf: Option<&[u8]> = None;
        let mut heap_buf: Option<&[u8]> = None;
        let mut stats_buf: Option<&[u8]> = None;
        let mut compressed_buf: Option<&[u8]> = None;

        while let Some(field) = reader.next_field()? {
            match (field.number, field.wire_type) {
                (1, WireType::LengthDelimited) => ftrace_buf = Some(field.as_bytes()),
                (2, WireType::LengthDelimited) => proc_tree_buf = Some(field.as_bytes()),
                (6, WireType::LengthDelimited) => clock_buf = Some(field.as_bytes()),
                (7, WireType::LengthDelimited) => sys_stats_buf = Some(field.as_bytes()),
                (8, WireType::Varint) => packet_ts = Some(field.as_i64()),
                (9, WireType::LengthDelimited) => proc_stats_buf = Some(field.as_bytes()),
                (10, WireType::Varint) => seq_id = field.as_u32(),
                (11, WireType::LengthDelimited) => track_ev_buf = Some(field.as_bytes()),
                (12, WireType::LengthDelimited) => intern_buf = Some(field.as_bytes()),
                (13, WireType::Varint) => seq_flags = field.as_u32(),
                (34, WireType::LengthDelimited) => packages_buf = Some(field.as_bytes()),
                (35, WireType::LengthDelimited) => stats_buf = Some(field.as_bytes()),
                (37, WireType::LengthDelimited) => profile_buf = Some(field.as_bytes()),
                (39, WireType::LengthDelimited) => log_buf = Some(field.as_bytes()),
                (50, WireType::LengthDelimited) => compressed_buf = Some(field.as_bytes()),
                (56, WireType::LengthDelimited) => heap_buf = Some(field.as_bytes()),
                (60, WireType::LengthDelimited) => track_desc_buf = Some(field.as_bytes()),
                (76, WireType::LengthDelimited) => frame_buf = Some(field.as_bytes()),
                _ => {}
            }
        }

        if let Some(comp) = compressed_buf {
            return self.decode_compressed_packets(comp, sink, progress, comp_depth);
        }

        // SEQ_INCREMENTAL_STATE_CLEARED resets sequence intern tables.
        if (seq_flags & 0x01) != 0 {
            self.intern_by_seq.remove(&seq_id);
        }

        if let Some(buf) = intern_buf {
            self.decode_interned_data(seq_id, buf)?;
        }

        let ts = packet_ts.unwrap_or(self.last_packet_ts);
        let adjusted_ts = ts.saturating_add(self.clock_offset_ns);
        if packet_ts.is_some() && adjusted_ts > MIN_VALID_TRACE_TS_NS {
            self.last_packet_ts = ts;
            sink.observe_ts(adjusted_ts);
        }

        if let Some(buf) = clock_buf {
            self.decode_clock_snapshot(buf)?;
        }
        // Decode `packages_list` (field 34) BEFORE `process_tree` so UID -> package mapping is warm early.
        if let Some(buf) = packages_buf {
            self.decode_packages_list(buf, sink)?;
        }
        if let Some(buf) = proc_tree_buf {
            self.decode_process_tree(buf, sink)?;
        }
        if let Some(buf) = proc_stats_buf {
            self.decode_process_stats(buf, adjusted_ts, sink)?;
        }
        if let Some(buf) = sys_stats_buf {
            self.decode_sys_stats(buf, adjusted_ts, sink)?;
        }
        if let Some(buf) = track_desc_buf {
            self.decode_track_descriptor(buf, sink)?;
        }
        if let Some(buf) = track_ev_buf {
            self.decode_track_event(seq_id, buf, adjusted_ts, sink)?;
        }
        if let Some(buf) = ftrace_buf {
            self.decode_ftrace_bundle(buf, sink)?;
        }
        if let Some(buf) = log_buf {
            self.decode_android_log(buf, sink)?;
        }
        if let Some(buf) = frame_buf {
            self.decode_frame_timeline(buf, adjusted_ts, sink)?;
        }
        if let Some(buf) = profile_buf {
            self.decode_profile_packet(buf, adjusted_ts, sink)?;
        }
        if let Some(buf) = heap_buf {
            self.decode_heap_graph(buf, sink)?;
        }
        if let Some(buf) = stats_buf {
            self.decode_trace_stats(buf)?;
        }

        let pkt_count = progress
            .packets_parsed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        self.packets_decoded = self.packets_decoded.saturating_add(1);
        if pkt_count % 4000 == 0 {
            progress
                .slices_ingested
                .store(sink.total_slices_seen(), std::sync::atomic::Ordering::Relaxed);
            progress
                .sched_ingested
                .store(sink.total_scheds_seen(), std::sync::atomic::Ordering::Relaxed);
            progress
                .tracks_ingested
                .store(sink.total_tracks_seen(), std::sync::atomic::Ordering::Relaxed);
            if sink.min_ts != i64::MAX {
                progress
                    .min_ts_ns
                    .store(sink.min_ts, std::sync::atomic::Ordering::Relaxed);
            }
            if sink.max_ts != i64::MIN {
                progress
                    .max_ts_ns
                    .store(sink.max_ts, std::sync::atomic::Ordering::Relaxed);
            }
            sink.flush_if_needed()?;
        }
        Ok(())
    }

    fn decode_compressed_packets(
        &mut self,
        compressed: &[u8],
        sink: &mut IngestSink<'_>,
        progress: &ParseProgress,
        comp_depth: u8,
    ) -> EngineResult<()> {
        if compressed.is_empty() {
            return Ok(());
        }
        if comp_depth >= MAX_COMPRESSED_DEPTH {
            self.malformed_packets_skipped = self.malformed_packets_skipped.saturating_add(1);
            if self.malformed_packets_skipped <= 10 {
                log::warn!(
                    "Skipped nested compressed_packets exceeding depth limit ({MAX_COMPRESSED_DEPTH})"
                );
            }
            return Ok(());
        }
        // Bounded inflate cap (64 MiB per compressed bundle) to avoid zip-bomb OOM on Android 17.
        const MAX_INFLATE_BYTES: u64 = 64 * 1024 * 1024;
        let mut inflated = Vec::new();
        let inflate_ok = if compressed.len() >= 2 && compressed[0] == 0x1F && compressed[1] == 0x8B {
            MultiGzDecoder::new(compressed)
                .take(MAX_INFLATE_BYTES)
                .read_to_end(&mut inflated)
                .is_ok()
        } else if compressed.len() >= 2
            && compressed[0] == 0x78
            && matches!(compressed[1], 0x01 | 0x5E | 0x9C | 0xDA)
            && (((compressed[0] as u16) << 8 | compressed[1] as u16) % 31 == 0)
        {
            ZlibDecoder::new(compressed)
                .take(MAX_INFLATE_BYTES)
                .read_to_end(&mut inflated)
                .is_ok()
        } else {
            let ok = ZlibDecoder::new(compressed)
                .take(MAX_INFLATE_BYTES)
                .read_to_end(&mut inflated)
                .is_ok();
            if ok && !inflated.is_empty() {
                true
            } else {
                inflated.clear();
                DeflateDecoder::new(compressed)
                    .take(MAX_INFLATE_BYTES)
                    .read_to_end(&mut inflated)
                    .is_ok()
            }
        };

        if !inflate_ok || inflated.is_empty() {
            self.malformed_packets_skipped = self.malformed_packets_skipped.saturating_add(1);
            if self.malformed_packets_skipped <= 10 {
                log::warn!(
                    "Skipped unreadable compressed_packets bundle ({} B)",
                    compressed.len()
                );
            }
            return Ok(());
        }

        self.compressed_packets_inflated = self.compressed_packets_inflated.saturating_add(1);
        progress
            .compressed_packets
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let mut reader = ProtoReader::new(&inflated);
        while let Ok(Some(field)) = reader.next_field() {
            if progress.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            if field.number == 1 && field.wire_type == WireType::LengthDelimited {
                match self.decode_packet_inner(
                    field.as_bytes(),
                    sink,
                    progress,
                    comp_depth.saturating_add(1),
                ) {
                    Ok(()) => {}
                    Err(EngineError::CorruptTrace(msg)) => {
                        self.malformed_packets_skipped =
                            self.malformed_packets_skipped.saturating_add(1);
                        if self.malformed_packets_skipped <= 10 {
                            log::warn!("Skipped malformed inner compressed packet: {msg}");
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// Decodes Perfetto `PackagesList` (TracePacket field 34) mapping Android UIDs to full package names.
    fn decode_packages_list(&mut self, buf: &[u8], sink: &mut IngestSink<'_>) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            if field.number == 1 && field.wire_type == WireType::LengthDelimited {
                let mut pr = field.reader();
                let mut name = String::new();
                let mut uid = 0u64;
                let mut debuggable = false;
                let mut profileable_from_shell = false;
                let mut version_code = 0i64;
                while let Some(pf) = pr.next_field()? {
                    match (pf.number, pf.wire_type) {
                        (1, WireType::LengthDelimited) => {
                            name = clean_proto_str(pf.as_str()).to_string();
                        }
                        (2, WireType::Varint) => uid = pf.as_u64(),
                        (3, WireType::Varint) => debuggable = pf.as_bool(),
                        (4, WireType::Varint) => profileable_from_shell = pf.as_bool(),
                        (5, WireType::Varint) => version_code = pf.as_i64(),
                        _ => {}
                    }
                }
                if !name.is_empty() && uid > 0 {
                    sink.register_package_info(PackageRecord {
                        name,
                        uid,
                        debuggable,
                        profileable_from_shell,
                        version_code,
                    });
                }
            }
        }
        Ok(())
    }

    fn decode_interned_data(&mut self, seq_id: u32, buf: &[u8]) -> EngineResult<()> {
        let state = self.intern_by_seq.entry(seq_id).or_default();
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            match field.number {
                1 => {
                    let (iid, name) = decode_iid_string(field.as_bytes())?;
                    if iid != 0 {
                        state.event_categories.insert(iid, name);
                    }
                }
                2 => {
                    let (iid, name) = decode_iid_string(field.as_bytes())?;
                    if iid != 0 {
                        state.event_names.insert(iid, name);
                    }
                }
                3 => {
                    let (iid, name) = decode_iid_string(field.as_bytes())?;
                    if iid != 0 {
                        state.debug_annotation_names.insert(iid, name);
                    }
                }
                5 => {
                    let (iid, name) = decode_iid_string(field.as_bytes())?;
                    if iid != 0 {
                        state.function_names.insert(iid, name);
                    }
                }
                6 => {
                    let mut fr = field.reader();
                    let mut iid = 0u64;
                    let mut frame = InternedFrame::default();
                    while let Some(ff) = fr.next_field()? {
                        match ff.number {
                            1 => iid = ff.as_u64(),
                            2 => frame.func_name_id = ff.as_u64(),
                            3 => frame.mapping_id = ff.as_u64(),
                            _ => {}
                        }
                    }
                    if iid != 0 {
                        state.frames.insert(iid, frame);
                    }
                }
                7 => {
                    let mut cr = field.reader();
                    let mut iid = 0u64;
                    let mut frame_ids = Vec::new();
                    while let Some(cf) = cr.next_field()? {
                        match cf.number {
                            1 => iid = cf.as_u64(),
                            2 => match cf.wire_type {
                                crate::parser::proto_wire::WireType::LengthDelimited => {
                                    frame_ids.extend(decode_packed_varints(cf.as_bytes()));
                                }
                                _ => frame_ids.push(cf.as_u64()),
                            },
                            _ => {}
                        }
                    }
                    if iid != 0 {
                        state.callstacks.insert(iid, frame_ids);
                    }
                }
                17 => {
                    let (iid, name) = decode_iid_string(field.as_bytes())?;
                    if iid != 0 {
                        state.mapping_paths.insert(iid, name);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn decode_clock_snapshot(&mut self, buf: &[u8]) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut boottime: Option<i64> = None;
        let mut realtime: Option<i64> = None;
        while let Some(field) = r.next_field()? {
            if field.number == 1 {
                let mut cr = field.reader();
                let mut cid = 0u32;
                let mut ts = 0i64;
                while let Some(cf) = cr.next_field()? {
                    match cf.number {
                        1 => cid = cf.as_u32(),
                        2 => ts = cf.as_i64(),
                        _ => {}
                    }
                }
                if cid == 6 {
                    boottime = Some(ts);
                } else if cid == 1 {
                    realtime = Some(ts);
                }
            }
        }
        if let (Some(bt), Some(_rt)) = (boottime, realtime) {
            if self.clock_offset_ns == 0 && bt >= 0 {
                self.clock_offset_ns = 0;
            }
        }
        Ok(())
    }

    fn decode_process_tree(&mut self, buf: &[u8], sink: &mut IngestSink<'_>) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            match field.number {
                1 => {
                    let mut pr = field.reader();
                    let mut pid = 0i32;
                    let mut ppid = 0i32;
                    let mut uid = 0i32;
                    let mut cmdline_first = String::new();
                    let mut cmdline = String::new();
                    while let Some(pf) = pr.next_field()? {
                        match pf.number {
                            1 => pid = pf.as_i32(),
                            2 => ppid = pf.as_i32(),
                            3 => {
                                let part = clean_proto_str(pf.as_str());
                                if !part.is_empty() {
                                    if cmdline_first.is_empty() {
                                        cmdline_first = part.to_string();
                                    }
                                    if !cmdline.is_empty() {
                                        cmdline.push(' ');
                                    }
                                    cmdline.push_str(part);
                                }
                            }
                            5 => uid = pf.as_i32(),
                            _ => {}
                        }
                    }
                    if pid > 0 {
                        let preferred = if !cmdline_first.is_empty() {
                            cmdline_first.as_str()
                        } else {
                            cmdline.split_whitespace().next().unwrap_or("")
                        };
                        let upid = sink.ensure_process(pid, preferred, &cmdline);
                        sink.update_process_meta(upid, ppid, uid, preferred, &cmdline);
                    }
                }
                2 => {
                    let mut tr = field.reader();
                    let mut tid = 0i32;
                    let mut tgid = 0i32;
                    let mut name = String::new();
                    while let Some(tf) = tr.next_field()? {
                        match tf.number {
                            1 => tid = tf.as_i32(),
                            2 => tgid = tf.as_i32(),
                            3 => name = clean_proto_str(tf.as_str()).to_string(),
                            _ => {}
                        }
                    }
                    if tid > 0 {
                        let is_foreign = tgid == 2 || is_foreign_daemon_thread(&name);
                        let utid = if is_foreign {
                            sink.ensure_thread(tid, 0, &name)
                        } else if tgid > 0 {
                            let upid = sink.ensure_process_comm(tgid, "");
                            sink.ensure_thread(tid, upid, &name)
                        } else {
                            // Never attach a thread to an app upid without explicit tgid == process.pid.
                            sink.ensure_thread(tid, 0, &name)
                        };
                        if !name.is_empty() {
                            sink.update_thread_name_prio(utid, &name, THREAD_NAME_PRIO_PROC_TREE);
                        }
                        if tid == self.last_sched_tid {
                            self.last_sched_tid = 0;
                        }
                        if tid == self.last_atrace_key.0 {
                            self.last_atrace_key = (0, 0);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn decode_process_stats(
        &mut self,
        buf: &[u8],
        ts_ns: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            if field.number == 1 {
                let mut pr = field.reader();
                let mut pid = 0i32;
                let mut vm_rss_kb = None;
                let mut rss_anon_kb = None;
                let mut rss_file_kb = None;
                let mut vm_swap_kb = None;
                let mut oom_score_adj = None;
                while let Some(pf) = pr.next_field()? {
                    match pf.number {
                        1 => pid = pf.as_i32(),
                        3 => vm_rss_kb = Some(pf.as_i64()),
                        4 => rss_anon_kb = Some(pf.as_i64()),
                        5 => rss_file_kb = Some(pf.as_i64()),
                        7 => vm_swap_kb = Some(pf.as_i64()),
                        9 => oom_score_adj = Some(pf.as_i64()),
                        _ => {}
                    }
                }
                if pid <= 0 {
                    continue;
                }
                let upid = sink.ensure_process_comm(pid, "");
                if let Some(v) = vm_rss_kb {
                    let tid = sink.ensure_counter_track("mem.rss", Some(upid), None, "bytes");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id: tid,
                        value: (v * 1024) as f64,
                        arg_set_id: None,
                    })?;
                }
                if let Some(v) = rss_anon_kb {
                    let tid = sink.ensure_counter_track("mem.rss.anon", Some(upid), None, "bytes");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id: tid,
                        value: (v * 1024) as f64,
                        arg_set_id: None,
                    })?;
                }
                if let Some(v) = rss_file_kb {
                    let tid = sink.ensure_counter_track("mem.rss.file", Some(upid), None, "bytes");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id: tid,
                        value: (v * 1024) as f64,
                        arg_set_id: None,
                    })?;
                }
                if let Some(v) = vm_swap_kb {
                    let tid = sink.ensure_counter_track("mem.swap", Some(upid), None, "bytes");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id: tid,
                        value: (v * 1024) as f64,
                        arg_set_id: None,
                    })?;
                }
                if let Some(v) = oom_score_adj {
                    let tid = sink.ensure_counter_track("oom_score_adj", Some(upid), None, "");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id: tid,
                        value: v as f64,
                        arg_set_id: None,
                    })?;
                }
            }
        }
        Ok(())
    }

    fn decode_sys_stats(
        &mut self,
        buf: &[u8],
        ts_ns: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            if field.number == 1 {
                let mut mr = field.reader();
                let mut key = 0u32;
                let mut val = 0u64;
                while let Some(mf) = mr.next_field()? {
                    match mf.number {
                        1 => key = mf.as_u32(),
                        2 => val = mf.as_u64(),
                        _ => {}
                    }
                }
                let name = match key {
                    1 => "sys.mem.total",
                    2 => "sys.mem.free",
                    3 => "sys.mem.available",
                    6 => "sys.mem.cached",
                    16 => "sys.swap.free",
                    _ => continue,
                };
                let tid = sink.ensure_counter_track(name, None, None, "bytes");
                sink.push_counter(CounterRecord {
                    ts: ts_ns,
                    track_id: tid,
                    value: (val as f64) * 1024.0,
                    arg_set_id: None,
                })?;
            }
        }
        Ok(())
    }

    fn decode_track_descriptor(
        &mut self,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut uuid = 0u64;
        let mut name = String::new();
        let mut proc_pid = None;
        let mut proc_name = String::new();
        let mut proc_cmdline_first = String::new();
        let mut proc_cmdline = String::new();
        let mut thread_pid = None;
        let mut thread_tid = None;
        let mut thread_name = String::new();
        let mut is_counter = false;
        let mut unit = String::new();

        while let Some(field) = r.next_field()? {
            match field.number {
                1 => uuid = field.as_u64(),
                2 => name = clean_proto_str(field.as_str()).to_string(),
                3 => {
                    let mut pr = field.reader();
                    while let Some(pf) = pr.next_field()? {
                        match pf.number {
                            1 => proc_pid = Some(pf.as_i32()),
                            2 => {
                                let part = clean_proto_str(pf.as_str());
                                if !part.is_empty() {
                                    if proc_cmdline_first.is_empty() {
                                        proc_cmdline_first = part.to_string();
                                    }
                                    if !proc_cmdline.is_empty() {
                                        proc_cmdline.push(' ');
                                    }
                                    proc_cmdline.push_str(part);
                                }
                            }
                            6 => proc_name = clean_proto_str(pf.as_str()).to_string(),
                            _ => {}
                        }
                    }
                }
                4 => {
                    let mut tr = field.reader();
                    while let Some(tf) = tr.next_field()? {
                        match tf.number {
                            1 => thread_pid = Some(tf.as_i32()),
                            2 => thread_tid = Some(tf.as_i32()),
                            5 => thread_name = clean_proto_str(tf.as_str()).to_string(),
                            _ => {}
                        }
                    }
                }
                8 => {
                    is_counter = true;
                    let mut cr = field.reader();
                    while let Some(cf) = cr.next_field()? {
                        if cf.number == 2 && cf.wire_type == WireType::LengthDelimited {
                            unit = clean_proto_str(cf.as_str()).to_string();
                        }
                    }
                }
                _ => {}
            }
        }

        if uuid == 0 {
            return Ok(());
        }

        let upid = match proc_pid.or(thread_pid) {
            Some(pid) if pid > 0 => {
                let preferred = if !proc_cmdline_first.is_empty() {
                    proc_cmdline_first.as_str()
                } else {
                    proc_name.as_str()
                };
                let u = sink.ensure_process(pid, preferred, &proc_cmdline);
                if !proc_name.is_empty() || !proc_cmdline.is_empty() {
                    sink.update_process_descriptor(u, &proc_name, &proc_cmdline);
                }
                Some(u)
            }
            _ => None,
        };
        let mut is_foreign_track = false;
        let utid = match (thread_tid, upid) {
            (Some(tid), Some(u)) if tid > 0 => {
                let pid_mismatch =
                    matches!((proc_pid, thread_pid), (Some(pp), Some(tp)) if pp != tp);
                let is_foreign = proc_pid.or(thread_pid) == Some(2)
                    || pid_mismatch
                    || is_foreign_daemon_thread(&thread_name)
                    || is_foreign_daemon_thread(&name);
                is_foreign_track = is_foreign;
                let target_upid = if is_foreign { 0 } else { u };
                let t = sink.ensure_thread(tid, target_upid, &thread_name);
                if !thread_name.is_empty() {
                    sink.update_thread_name_prio(t, &thread_name, THREAD_NAME_PRIO_TRACK_DESC);
                }
                Some(t)
            }
            _ => None,
        };

        let track_upid = if is_foreign_track { Some(0) } else { upid };
        let track_id = if is_counter {
            sink.ensure_counter_track(&name, track_upid, utid, &unit)
        } else if let (Some(u_t), Some(u_p)) = (utid, track_upid) {
            sink.ensure_thread_track(u_t, u_p, if name.is_empty() { &thread_name } else { &name })
        } else {
            sink.ensure_async_track(&name, track_upid)
        };

        self.track_uuid_to_id.insert(uuid, track_id);
        self.track_uuid_owner.insert(uuid, (track_upid, utid));
        if uuid != 0 {
            self.last_track_uuid = uuid;
            self.last_track_id = track_id;
            self.last_track_owner = (track_upid, utid);
        }
        if let Some(tid) = thread_tid {
            if tid == self.last_sched_tid {
                self.last_sched_tid = 0;
            }
            if tid == self.last_atrace_key.0 {
                self.last_atrace_key = (0, 0);
            }
        }
        Ok(())
    }

    fn decode_track_event(
        &mut self,
        seq_id: u32,
        buf: &[u8],
        ts_ns: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut ev_type = 0u32;
        let mut track_uuid = 0u64;
        let mut name_raw: Option<String> = None;
        let mut name_iid: Option<u64> = None;
        let mut cat_raw: Option<String> = None;
        let mut cat_iid: Option<u64> = None;
        let mut counter_i64: Option<i64> = None;
        let mut counter_f64: Option<f64> = None;
        let mut flow_ids: Vec<i64> = Vec::new();
        let mut term_flow_ids: Vec<i64> = Vec::new();
        let mut args: Vec<(String, String, Option<i64>, Option<f64>, Option<String>)> = Vec::new();

        while let Some(field) = r.next_field()? {
            match field.number {
                3 => cat_iid = Some(field.as_u64()),
                4 => {
                    let (k, vt, iv, fv, sv) = self.decode_debug_annotation(seq_id, field.as_bytes())?;
                    if !k.is_empty() {
                        args.push((k, vt, iv, fv, sv));
                    }
                }
                9 => ev_type = field.as_u32(),
                10 => name_iid = Some(field.as_u64()),
                11 => track_uuid = field.as_u64(),
                22 => {
                    if cat_raw.is_none() {
                        cat_raw = Some(field.as_str().to_string());
                    }
                }
                23 => name_raw = Some(field.as_str().to_string()),
                30 => counter_i64 = Some(field.as_i64()),
                44 => counter_f64 = Some(field.as_f64()),
                47 => flow_ids.push(field.as_i64()),
                48 => term_flow_ids.push(field.as_i64()),
                _ => {}
            }
        }

        let name = name_raw
            .or_else(|| {
                name_iid.and_then(|iid| {
                    self.intern_by_seq
                        .get(&seq_id)
                        .and_then(|s| s.event_names.get(&iid).cloned())
                })
            })
            .unwrap_or_default();
        let cat = cat_raw
            .or_else(|| {
                cat_iid.and_then(|iid| {
                    self.intern_by_seq
                        .get(&seq_id)
                        .and_then(|s| s.event_categories.get(&iid).cloned())
                })
            })
            .unwrap_or_default();

        let (track_id, (upid, utid)) = if track_uuid != 0 && track_uuid == self.last_track_uuid && self.last_track_id > 0 {
            (self.last_track_id, self.last_track_owner)
        } else {
            let id = self
                .track_uuid_to_id
                .get(&track_uuid)
                .copied()
                .unwrap_or_else(|| {
                    let id = if self.track_uuid_to_id.len() >= 512 {
                        sink.ensure_async_track("Unlinked TrackEvents", Some(0))
                    } else {
                        sink.ensure_async_track(&format!("Track {track_uuid}"), Some(0))
                    };
                    self.track_uuid_to_id.insert(track_uuid, id);
                    self.track_uuid_owner.insert(track_uuid, (Some(0), None));
                    id
                });
            let owner = self
                .track_uuid_owner
                .get(&track_uuid)
                .copied()
                .unwrap_or((None, None));
            if track_uuid != 0 {
                self.last_track_uuid = track_uuid;
                self.last_track_id = id;
                self.last_track_owner = owner;
            }
            (id, owner)
        };

        let arg_set_id = if args.is_empty() {
            None
        } else {
            let asid = sink.next_arg_set_id();
            for (k, vt, iv, fv, sv) in args {
                sink.push_arg(ArgRecord {
                    arg_set_id: asid,
                    key: k,
                    value_type: vt,
                    int_value: iv,
                    real_value: fv,
                    string_value: sv,
                })?;
            }
            Some(asid)
        };

        match ev_type {
            // TYPE_SLICE_BEGIN
            1 => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                let sid = sink.next_slice_id();
                for fid in flow_ids {
                    self.open_flows.insert(fid, sid);
                }
                for fid in term_flow_ids {
                    if let Some(src) = self.open_flows.remove(&fid) {
                        sink.push_flow(FlowRecord {
                            flow_id: fid,
                            slice_out: src,
                            slice_in: sid,
                        })?;
                    }
                }
                let name_id = sink.arena.intern(&name);
                let category_id = sink.arena.intern(&cat);
                self.push_pending_slice(
                    PendingSliceEvent {
                        track_id,
                        ts: ts_ns,
                        seq_order: 0,
                        slice_id: sid,
                        arg_set_id: arg_set_id.unwrap_or(-1),
                        utid: utid.unwrap_or(-1),
                        upid: upid.unwrap_or(-1),
                        name_id,
                        category_id,
                        kind: SLICE_KIND_BEGIN,
                    },
                    sink,
                )?;
            }
            // TYPE_SLICE_END
            2 => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                self.push_pending_slice(
                    PendingSliceEvent {
                        track_id,
                        ts: ts_ns,
                        seq_order: 0,
                        slice_id: 0,
                        arg_set_id: -1,
                        utid: utid.unwrap_or(-1),
                        upid: upid.unwrap_or(-1),
                        name_id: 0,
                        category_id: 0,
                        kind: SLICE_KIND_END,
                    },
                    sink,
                )?;
            }
            // TYPE_INSTANT
            3 => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                let sid = sink.next_slice_id();
                let name_id = sink.arena.intern(&name);
                let category_id = sink.arena.intern(&cat);
                self.push_pending_slice(
                    PendingSliceEvent {
                        track_id,
                        ts: ts_ns,
                        seq_order: 0,
                        slice_id: sid,
                        arg_set_id: arg_set_id.unwrap_or(-1),
                        utid: utid.unwrap_or(-1),
                        upid: upid.unwrap_or(-1),
                        name_id,
                        category_id,
                        kind: SLICE_KIND_INSTANT,
                    },
                    sink,
                )?;
            }
            // TYPE_COUNTER
            4 => {
                let val = counter_f64.or_else(|| counter_i64.map(|v| v as f64)).unwrap_or(0.0);
                sink.push_counter(CounterRecord {
                    ts: ts_ns,
                    track_id,
                    value: val,
                    arg_set_id,
                })?;
            }
            _ => {}
        }
        Ok(())
    }

    fn decode_debug_annotation(
        &self,
        seq_id: u32,
        buf: &[u8],
    ) -> EngineResult<(String, String, Option<i64>, Option<f64>, Option<String>)> {
        let mut r = ProtoReader::new(buf);
        let mut name = String::new();
        let mut name_iid = 0u64;
        let mut vtype = String::from("string");
        let mut int_val = None;
        let mut real_val = None;
        let mut str_val = None;

        while let Some(field) = r.next_field()? {
            match field.number {
                1 => name_iid = field.as_u64(),
                2 => {
                    vtype = String::from("bool");
                    int_val = Some(if field.as_bool() { 1 } else { 0 });
                }
                3 => {
                    vtype = String::from("uint");
                    int_val = Some(field.as_i64());
                }
                4 => {
                    vtype = String::from("int");
                    int_val = Some(field.as_i64());
                }
                5 => {
                    vtype = String::from("real");
                    real_val = Some(field.as_f64());
                }
                6 => {
                    vtype = String::from("string");
                    str_val = Some(field.as_str().to_string());
                }
                10 => name = field.as_str().to_string(),
                _ => {}
            }
        }
        if name.is_empty() && name_iid != 0 {
            if let Some(n) = self
                .intern_by_seq
                .get(&seq_id)
                .and_then(|s| s.debug_annotation_names.get(&name_iid))
            {
                name = n.clone();
            }
        }
        Ok((name, vtype, int_val, real_val, str_val))
    }

    fn decode_ftrace_bundle(&mut self, buf: &[u8], sink: &mut IngestSink<'_>) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut cpu = 0i32;
        let mut compact_buf: Option<&[u8]> = None;
        let mut events: Vec<&[u8]> = Vec::new();
        while let Some(field) = r.next_field()? {
            match field.number {
                1 => cpu = field.as_i32(),
                2 => events.push(field.as_bytes()),
                4 => compact_buf = Some(field.as_bytes()),
                _ => {}
            }
        }
        // Decode `cpu` (field 1) first regardless of field order so sched rows land on the right core.
        if let Some(cb) = compact_buf {
            self.decode_compact_sched(cpu, cb, sink)?;
        }
        for ev in events {
            if let Err(EngineError::CorruptTrace(msg)) = self.decode_ftrace_event(cpu, ev, sink) {
                self.malformed_packets_skipped = self.malformed_packets_skipped.saturating_add(1);
                if self.malformed_packets_skipped <= 10 {
                    log::warn!("Skipped malformed ftrace event on cpu {cpu}: {msg}");
                }
            }
        }
        Ok(())
    }

    /// Decodes Perfetto `FtraceEventBundle.CompactSched` (field 4), enabled by default on
    /// Android 12–17 Perfetto captures for compact `sched_switch` and `sched_waking` telemetry.
    fn decode_compact_sched(
        &mut self,
        cpu: i32,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut intern_table: Vec<String> = Vec::new();
        let mut switch_ts_deltas: Vec<u64> = Vec::new();
        let mut switch_prev_state: Vec<i64> = Vec::new();
        let mut switch_next_pid: Vec<i32> = Vec::new();
        let mut switch_next_prio: Vec<i32> = Vec::new();
        let mut switch_next_comm_idx: Vec<u32> = Vec::new();

        let mut waking_ts_deltas: Vec<u64> = Vec::new();
        let mut waking_pid: Vec<i32> = Vec::new();
        let mut waking_target_cpu: Vec<i32> = Vec::new();
        let mut waking_prio: Vec<i32> = Vec::new();
        let mut waking_comm_idx: Vec<u32> = Vec::new();

        while let Some(field) = r.next_field()? {
            match field.number {
                // Perfetto `FtraceEventBundle.CompactSched` exact protobuf tags:
                // 1=switch_timestamp, 2=switch_prev_state, 3=switch_next_pid,
                // 4=switch_next_prio, 5=intern_table, 6=switch_next_comm_index.
                1 => switch_ts_deltas.extend(decode_packed_varints(field.as_bytes())),
                2 => switch_prev_state.extend(decode_packed_i64s(field.as_bytes())),
                3 => switch_next_pid.extend(decode_packed_i32s(field.as_bytes())),
                4 => switch_next_prio.extend(decode_packed_i32s(field.as_bytes())),
                5 => intern_table.push(field.as_str().to_string()),
                6 => switch_next_comm_idx.extend(decode_packed_u32s(field.as_bytes())),
                7 => waking_ts_deltas.extend(decode_packed_varints(field.as_bytes())),
                8 => waking_pid.extend(decode_packed_i32s(field.as_bytes())),
                9 => waking_target_cpu.extend(decode_packed_i32s(field.as_bytes())),
                10 => waking_prio.extend(decode_packed_i32s(field.as_bytes())),
                11 => waking_comm_idx.extend(decode_packed_u32s(field.as_bytes())),
                _ => {}
            }
        }

        // First expand compact waking events (delta-encoded timestamps: first is absolute).
        let mut waking_ts = 0u64;
        let waking_count = waking_ts_deltas.len().min(waking_pid.len());
        for i in 0..waking_count {
            if i == 0 {
                waking_ts = waking_ts_deltas[i];
            } else {
                waking_ts = waking_ts.saturating_add(waking_ts_deltas[i]);
            }
            let ts_ns = (waking_ts as i64).saturating_add(self.clock_offset_ns);
            if ts_ns < MIN_VALID_TRACE_TS_NS {
                continue;
            }
            let pid = waking_pid[i];
            if pid <= 0 {
                continue;
            }
            let comm = waking_comm_idx
                .get(i)
                .and_then(|&idx| intern_table.get(idx as usize))
                .map(|s| clean_proto_str(s.as_str()))
                .unwrap_or("");
            let _tcpu = waking_target_cpu.get(i).copied().unwrap_or(cpu);
            let _prio = waking_prio.get(i).copied().unwrap_or(120);
            sink.observe_ts(ts_ns);
            let utid = if pid == self.last_sched_tid && self.last_sched_utid > 0 {
                self.last_sched_utid
            } else {
                let (_upid, u) = sink.ensure_thread_sched(pid, "");
                self.last_sched_tid = pid;
                self.last_sched_utid = u;
                u
            };
            if !comm.is_empty() {
                sink.update_thread_name_prio(utid, comm, THREAD_NAME_PRIO_WAKING);
            }
            self.push_pending_sched(
                PendingSchedEvent {
                    ts: ts_ns,
                    prev_utid: 0,
                    next_utid: utid,
                    prev_state: 0,
                    cpu: -1,
                    prio: _prio,
                    kind: SCHED_KIND_WAKING,
                },
                sink,
            )?;
        }

        // Next expand compact sched_switch events (delta-encoded timestamps: first is absolute).
        let mut switch_ts = 0u64;
        let switch_count = switch_ts_deltas.len().min(switch_next_pid.len());
        for i in 0..switch_count {
            if i == 0 {
                switch_ts = switch_ts_deltas[i];
            } else {
                switch_ts = switch_ts.saturating_add(switch_ts_deltas[i]);
            }
            let ts_ns = (switch_ts as i64).saturating_add(self.clock_offset_ns);
            if ts_ns < MIN_VALID_TRACE_TS_NS {
                continue;
            }
            let prev_state_raw = switch_prev_state.get(i).copied().unwrap_or(0) as u64;
            let next_pid = switch_next_pid[i];
            let next_prio = switch_next_prio.get(i).copied().unwrap_or(120);
            let next_comm = switch_next_comm_idx
                .get(i)
                .and_then(|&idx| intern_table.get(idx as usize))
                .map(|s| clean_proto_str(s.as_str()))
                .unwrap_or("");

            sink.observe_ts(ts_ns);
            let next_utid = if next_pid > 0 {
                let n_utid = if next_pid == self.last_sched_tid && self.last_sched_utid > 0 {
                    self.last_sched_utid
                } else {
                    let (_n_upid, u) = sink.ensure_thread_sched(next_pid, "");
                    self.last_sched_tid = next_pid;
                    self.last_sched_utid = u;
                    u
                };
                if !next_comm.is_empty() {
                    sink.update_thread_name_prio(n_utid, next_comm, THREAD_NAME_PRIO_SCHED_SWITCH);
                }
                n_utid
            } else {
                0
            };
            self.compact_switch_decoded = self.compact_switch_decoded.saturating_add(1);
            self.push_pending_sched(
                PendingSchedEvent {
                    ts: ts_ns,
                    prev_utid: 0,
                    next_utid,
                    prev_state: prev_state_raw,
                    cpu,
                    prio: next_prio,
                    kind: SCHED_KIND_SWITCH,
                },
                sink,
            )?;
        }
        Ok(())
    }

    fn decode_ftrace_event(
        &mut self,
        cpu: i32,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        // Two-pass header extraction guarantees `ts_ns` and `pid` are available even if
        // protobuf fields are serialized out of tag order.
        let mut ts_ns = 0i64;
        let mut pid = 0i32;
        {
            let mut hdr = ProtoReader::new(buf);
            while let Some(field) = hdr.next_field()? {
                match field.number {
                    1 => ts_ns = field.as_i64().saturating_add(self.clock_offset_ns),
                    2 => pid = field.as_i32(),
                    _ => {}
                }
            }
        }

        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            match field.number {
                1 | 2 => {}
                3 => {
                    // print (atrace B/E/C/I/S/F)
                    let mut pr = field.reader();
                    while let Some(pf) = pr.next_field()? {
                        if pf.number == 2 {
                            sink.observe_ts(ts_ns);
                            self.decode_atrace_print(pid, ts_ns, pf.as_str(), sink)?;
                        }
                    }
                }
                4 => {
                    sink.observe_ts(ts_ns);
                    self.decode_sched_switch(cpu, ts_ns, field.as_bytes(), sink)?;
                }
                6 | 77 => {
                    // sched_wakeup / sched_waking
                    sink.observe_ts(ts_ns);
                    self.decode_sched_waking(pid, ts_ns, field.as_bytes(), sink)?;
                }
                11 => {
                    sink.observe_ts(ts_ns);
                    let mut cr = field.reader();
                    let mut freq = 0u64;
                    let mut target_cpu = cpu;
                    while let Some(cf) = cr.next_field()? {
                        match cf.number {
                            1 => freq = cf.as_u64(),
                            2 => target_cpu = cf.as_i32(),
                            _ => {}
                        }
                    }
                    let track_id = sink.ensure_counter_track(
                        &format!("CPU {target_cpu} Frequency"),
                        None,
                        None,
                        "kHz",
                    );
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id,
                        value: freq as f64,
                        arg_set_id: None,
                    })?;
                }
                61 => {
                    sink.observe_ts(ts_ns);
                    self.decode_binder_transaction(pid, ts_ns, field.as_bytes(), sink)?;
                }
                62 => {
                    sink.observe_ts(ts_ns);
                    self.decode_binder_received(ts_ns, field.as_bytes(), sink)?;
                }
                74 => {
                    sink.observe_ts(ts_ns);
                    let (upid, utid) = sink.ensure_thread_unmapped(pid, "");
                    let track_id = sink.ensure_thread_track(utid, upid, "");
                    let sid = sink.next_slice_id();
                    let name_id = sink.arena.intern("binder_lock");
                    let category_id = sink.arena.intern("binder");
                    sink.push_slice(SliceRecord {
                        id: sid,
                        track_id,
                        ts: ts_ns,
                        dur: 0,
                        depth: 0,
                        name_id,
                        category_id,
                        arg_set_id: None,
                        parent_id: None,
                        utid: Some(utid),
                        upid: Some(upid),
                        self_dur: 0,
                        is_incomplete: false,
                    })?;
                }
                82 => {
                    // rss_stat
                    sink.observe_ts(ts_ns);
                    let mut rr = field.reader();
                    let mut member = 0i32;
                    let mut size = 0i64;
                    while let Some(rf) = rr.next_field()? {
                        match rf.number {
                            3 => member = rf.as_i32(),
                            4 => size = rf.as_i64(),
                            _ => {}
                        }
                    }
                    let name = match member {
                        0 => "mem.rss.file",
                        1 => "mem.rss.anon",
                        2 => "mem.swap",
                        3 => "mem.rss.shmem",
                        _ => "mem.rss.other",
                    };
                    let (upid, _utid) = sink.ensure_thread_unmapped(pid, "");
                    let track_id = sink.ensure_counter_track(name, Some(upid), None, "bytes");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id,
                        value: size as f64,
                        arg_set_id: None,
                    })?;
                }
                92 | 93 => {
                    sink.observe_ts(ts_ns);
                    let (upid, utid) = sink.ensure_thread_unmapped(pid, "");
                    let track_id = sink.ensure_thread_track(utid, upid, "");
                    let label = if field.number == 92 {
                        "mm_vmscan_direct_reclaim_begin"
                    } else {
                        "mm_vmscan_direct_reclaim_end"
                    };
                    let sid = sink.next_slice_id();
                    let name_id = sink.arena.intern(label);
                    let category_id = sink.arena.intern("memory");
                    sink.push_slice(SliceRecord {
                        id: sid,
                        track_id,
                        ts: ts_ns,
                        dur: 0,
                        depth: 0,
                        name_id,
                        category_id,
                        arg_set_id: None,
                        parent_id: None,
                        utid: Some(utid),
                        upid: Some(upid),
                        self_dur: 0,
                        is_incomplete: false,
                    })?;
                }
                109 => {
                    // oom_score_adj_update
                    sink.observe_ts(ts_ns);
                    let mut or = field.reader();
                    let mut opid = pid;
                    let mut score = 0i64;
                    while let Some(of) = or.next_field()? {
                        match of.number {
                            1 => opid = of.as_i32(),
                            3 => score = of.as_i64(),
                            _ => {}
                        }
                    }
                    let (upid, _utid) = sink.ensure_thread_unmapped(opid, "");
                    let track_id = sink.ensure_counter_track("oom_score_adj", Some(upid), None, "");
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id,
                        value: score as f64,
                        arg_set_id: None,
                    })?;
                }
                152 | 154 => {
                    // android_fs_dataread_start / datawrite_start
                    sink.observe_ts(ts_ns);
                    let mut fr = field.reader();
                    let mut path = String::new();
                    let mut bytes = 0i64;
                    let mut fpid = pid;
                    while let Some(ff) = fr.next_field()? {
                        match ff.number {
                            1 => bytes = ff.as_i64(),
                            5 => path = ff.as_str().to_string(),
                            6 => fpid = ff.as_i32(),
                            _ => {}
                        }
                    }
                    let (upid, utid) = sink.ensure_thread_unmapped(fpid, "");
                    let track_id = sink.ensure_thread_track(utid, upid, "");
                    let op = if field.number == 152 { "fs_read" } else { "fs_write" };
                    let label = if path.is_empty() {
                        format!("{op} ({bytes}B)")
                    } else {
                        format!("{op}: {path} ({bytes}B)")
                    };
                    let sid = sink.next_slice_id();
                    let name_id = sink.arena.intern(&label);
                    let category_id = sink.arena.intern("io");
                    sink.push_slice(SliceRecord {
                        id: sid,
                        track_id,
                        ts: ts_ns,
                        dur: 0,
                        depth: 0,
                        name_id,
                        category_id,
                        arg_set_id: None,
                        parent_id: None,
                        utid: Some(utid),
                        upid: Some(upid),
                        self_dur: 0,
                        is_incomplete: false,
                    })?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn decode_atrace_print(
        &mut self,
        tid: i32,
        ts_ns: i64,
        raw: &str,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let trimmed = raw.trim_end_matches(&['\n', '\r'][..]);
        let mut parts = trimmed.split('|');
        let phase = match parts.next() {
            Some(p) if !p.is_empty() => p.as_bytes()[0],
            _ => return Ok(()),
        };
        // Support both `E|<pid>` and bare `E` (leaving thread unmapped if `tgid` is absent).
        let parsed_tgid = parts
            .next()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&v| v > 0);
        let tgid_key = parsed_tgid.unwrap_or(0);
        let (upid, utid, cached_track_id) = if tid > 0 && self.last_atrace_key == (tid, tgid_key) {
            self.last_atrace_val
        } else {
            let (p, t) = if let Some(tgid) = parsed_tgid {
                let p = sink.ensure_process_comm(tgid, "");
                let t = sink.ensure_thread(tid.max(0), p, "");
                (p, t)
            } else {
                sink.ensure_thread_unmapped(tid.max(0), "")
            };
            let tr = if matches!(phase, b'B' | b'E' | b'I' | b'N') {
                sink.ensure_thread_track(t, p, "")
            } else {
                0
            };
            if tid > 0 {
                self.last_atrace_key = (tid, tgid_key);
                self.last_atrace_val = (p, t, tr);
            }
            (p, t, tr)
        };

        match phase {
            b'B' => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                let name = parts.next().unwrap_or("");
                let track_id = if cached_track_id > 0 {
                    cached_track_id
                } else {
                    let tr = sink.ensure_thread_track(utid, upid, "");
                    if tid > 0 {
                        self.last_atrace_val.2 = tr;
                    }
                    tr
                };
                let sid = sink.next_slice_id();
                let name_id = sink.arena.intern(name);
                let category_id = sink.arena.intern("atrace");
                self.push_pending_slice(
                    PendingSliceEvent {
                        track_id,
                        ts: ts_ns,
                        seq_order: 0,
                        slice_id: sid,
                        arg_set_id: -1,
                        utid,
                        upid,
                        name_id,
                        category_id,
                        kind: SLICE_KIND_BEGIN,
                    },
                    sink,
                )?;
            }
            b'E' => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                let track_id = if cached_track_id > 0 {
                    cached_track_id
                } else {
                    let tr = sink.ensure_thread_track(utid, upid, "");
                    if tid > 0 {
                        self.last_atrace_val.2 = tr;
                    }
                    tr
                };
                self.push_pending_slice(
                    PendingSliceEvent {
                        track_id,
                        ts: ts_ns,
                        seq_order: 0,
                        slice_id: 0,
                        arg_set_id: -1,
                        utid,
                        upid,
                        name_id: 0,
                        category_id: 0,
                        kind: SLICE_KIND_END,
                    },
                    sink,
                )?;
            }
            b'I' | b'N' => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                let name = parts.next().unwrap_or("");
                let track_id = if cached_track_id > 0 {
                    cached_track_id
                } else {
                    let tr = sink.ensure_thread_track(utid, upid, "");
                    if tid > 0 {
                        self.last_atrace_val.2 = tr;
                    }
                    tr
                };
                let sid = sink.next_slice_id();
                let name_id = sink.arena.intern(name);
                let category_id = sink.arena.intern("atrace");
                self.push_pending_slice(
                    PendingSliceEvent {
                        track_id,
                        ts: ts_ns,
                        seq_order: 0,
                        slice_id: sid,
                        arg_set_id: -1,
                        utid,
                        upid,
                        name_id,
                        category_id,
                        kind: SLICE_KIND_INSTANT,
                    },
                    sink,
                )?;
            }
            b'C' => {
                let name = parts.next().unwrap_or("");
                let val = parts
                    .next()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .unwrap_or(0.0);
                let track_id = sink.ensure_counter_track(name, Some(upid), None, "");
                sink.push_counter(CounterRecord {
                    ts: ts_ns,
                    track_id,
                    value: val,
                    arg_set_id: None,
                })?;
            }
            b'S' | b'F' => {
                if ts_ns < MIN_VALID_TRACE_TS_NS {
                    return Ok(());
                }
                let name = parts.next().unwrap_or("");
                let cookie = parts.next().unwrap_or("0");
                // Pass bare `name` (never `#{cookie}`) so async tracks deduplicate cleanly.
                let track_id = sink.ensure_async_track(name, Some(upid));
                let cookie_hash = hash_cookie(cookie);
                let (name_id, category_id) = if phase == b'S' {
                    (sink.arena.intern(name), sink.arena.intern("async"))
                } else {
                    (0, 0)
                };
                self.push_pending_async(
                    PendingAsyncEvent {
                        track_id,
                        cookie_hash,
                        ts: ts_ns,
                        utid,
                        upid,
                        name_id,
                        category_id,
                        is_start: if phase == b'S' { 1 } else { 0 },
                    },
                    sink,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    fn decode_sched_switch(
        &mut self,
        cpu: i32,
        ts_ns: i64,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        if ts_ns < MIN_VALID_TRACE_TS_NS {
            return Ok(());
        }
        let mut r = ProtoReader::new(buf);
        let mut prev_comm = String::new();
        let mut prev_pid = 0i32;
        let mut prev_prio = 120i32;
        let mut prev_state = 0u64;
        let mut next_comm = String::new();
        let mut next_pid = 0i32;
        let mut next_prio = 120i32;

        while let Some(field) = r.next_field()? {
            match field.number {
                1 => prev_comm = clean_proto_str(field.as_str()).to_string(),
                2 => prev_pid = field.as_i32(),
                3 => prev_prio = field.as_i32(),
                4 => prev_state = field.as_u64(),
                5 => next_comm = clean_proto_str(field.as_str()).to_string(),
                6 => next_pid = field.as_i32(),
                7 => next_prio = field.as_i32(),
                _ => {}
            }
        }

        let prev_utid = if prev_pid > 0 {
            let p_utid = if prev_pid == self.last_sched_tid && self.last_sched_utid > 0 {
                self.last_sched_utid
            } else {
                let (_p_upid, u) = sink.ensure_thread_sched(prev_pid, "");
                self.last_sched_tid = prev_pid;
                self.last_sched_utid = u;
                u
            };
            if !prev_comm.is_empty() {
                sink.update_thread_name_prio(p_utid, &prev_comm, THREAD_NAME_PRIO_SCHED_SWITCH);
            }
            p_utid
        } else {
            0
        };
        let next_utid = if next_pid > 0 {
            let n_utid = if next_pid == self.last_sched_tid && self.last_sched_utid > 0 {
                self.last_sched_utid
            } else {
                let (_n_upid, u) = sink.ensure_thread_sched(next_pid, "");
                self.last_sched_tid = next_pid;
                self.last_sched_utid = u;
                u
            };
            if !next_comm.is_empty() {
                sink.update_thread_name_prio(n_utid, &next_comm, THREAD_NAME_PRIO_SCHED_SWITCH);
            }
            n_utid
        } else {
            0
        };

        self.legacy_switch_decoded = self.legacy_switch_decoded.saturating_add(1);
        self.push_pending_sched(
            PendingSchedEvent {
                ts: ts_ns,
                prev_utid,
                next_utid,
                prev_state,
                cpu,
                prio: if next_prio != 0 { next_prio } else { prev_prio },
                kind: SCHED_KIND_SWITCH,
            },
            sink,
        )?;
        Ok(())
    }

    fn decode_sched_waking(
        &mut self,
        waker_pid: i32,
        ts_ns: i64,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        if ts_ns < MIN_VALID_TRACE_TS_NS {
            return Ok(());
        }
        let mut r = ProtoReader::new(buf);
        let mut wakee_pid = 0i32;
        let mut wakee_comm = String::new();
        while let Some(field) = r.next_field()? {
            match field.number {
                1 => wakee_comm = clean_proto_str(field.as_str()).to_string(),
                2 => wakee_pid = field.as_i32(),
                _ => {}
            }
        }
        if wakee_pid > 0 {
            let w_utid = if wakee_pid == self.last_sched_tid && self.last_sched_utid > 0 {
                self.last_sched_utid
            } else {
                let (_w_upid, u) = sink.ensure_thread_sched(wakee_pid, "");
                self.last_sched_tid = wakee_pid;
                self.last_sched_utid = u;
                u
            };
            if !wakee_comm.is_empty() {
                sink.update_thread_name_prio(w_utid, &wakee_comm, THREAD_NAME_PRIO_WAKING);
            }
            let src_utid = if waker_pid > 0 {
                if waker_pid == self.last_sched_tid && self.last_sched_utid > 0 {
                    self.last_sched_utid
                } else {
                    let (_src_upid, u) = sink.ensure_thread_sched(waker_pid, "");
                    self.last_sched_tid = waker_pid;
                    self.last_sched_utid = u;
                    u
                }
            } else {
                0
            };
            self.push_pending_sched(
                PendingSchedEvent {
                    ts: ts_ns,
                    prev_utid: src_utid,
                    next_utid: w_utid,
                    prev_state: 0,
                    cpu: -1,
                    prio: 120,
                    kind: SCHED_KIND_WAKING,
                },
                sink,
            )?;
        }
        Ok(())
    }

    fn decode_binder_transaction(
        &mut self,
        client_tid: i32,
        ts_ns: i64,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut debug_id = 0i64;
        let mut to_proc = 0i32;
        let mut to_thread = 0i32;
        let mut is_reply = false;
        let mut code = 0i32;
        let mut flags = 0i32;
        while let Some(field) = r.next_field()? {
            match field.number {
                1 => debug_id = field.as_i64(),
                3 => to_proc = field.as_i32(),
                4 => to_thread = field.as_i32(),
                5 => is_reply = field.as_bool(),
                6 => code = field.as_i32(),
                7 => flags = field.as_i32(),
                _ => {}
            }
        }
        let (client_upid, client_utid) = sink.ensure_thread_unmapped(client_tid, "");
        self.pending_binders.insert(
            debug_id,
            PendingBinder {
                debug_id,
                ts: ts_ns,
                client_utid,
                client_upid,
                server_pid: to_proc,
                server_tid: to_thread,
                code,
                flags,
                is_reply,
            },
        );
        Ok(())
    }

    fn decode_binder_received(
        &mut self,
        ts_ns: i64,
        buf: &[u8],
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut debug_id = 0i64;
        while let Some(field) = r.next_field()? {
            if field.number == 1 {
                debug_id = field.as_i64();
            }
        }
        if let Some(b) = self.pending_binders.remove(&debug_id) {
            let dur = (ts_ns - b.ts).max(0);
            sink.push_binder_txn(BinderTxnRecord {
                debug_id: b.debug_id,
                ts: b.ts,
                dur,
                client_utid: b.client_utid,
                client_upid: b.client_upid,
                server_pid: b.server_pid,
                server_tid: b.server_tid,
                code: b.code,
                flags: b.flags,
                is_reply: b.is_reply,
                interface_name: format!("tx_code_{}", b.code),
            })?;
        }
        Ok(())
    }

    fn decode_android_log(&mut self, buf: &[u8], sink: &mut IngestSink<'_>) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            if field.number == 1 && field.wire_type == WireType::LengthDelimited {
                let mut er = field.reader();
                let mut pid = 0i32;
                let mut tid = 0i32;
                let mut uid = 0i32;
                let mut ts = 0i64;
                let mut prio = 4i32;
                let mut tag = String::new();
                let mut msg = String::new();
                // Real Perfetto AndroidLogPacket.LogEvent proto tags:
                // 1=log_id, 2=pid, 3=tid, 4=uid, 5=timestamp, 6=tag, 7=prio, 8=message
                while let Some(ef) = er.next_field()? {
                    match (ef.number, ef.wire_type) {
                        (2, WireType::Varint) => pid = ef.as_i32(),
                        (3, WireType::Varint) => tid = ef.as_i32(),
                        (4, WireType::Varint) => uid = ef.as_i32(),
                        (5, WireType::Varint) => ts = ef.as_i64(),
                        (6, WireType::LengthDelimited) => tag = clean_proto_str(ef.as_str()).to_string(),
                        (7, WireType::Varint) => prio = ef.as_i32(),
                        (8, WireType::LengthDelimited) => msg = clean_proto_str(ef.as_str()).to_string(),
                        _ => {}
                    }
                }
                let upid = if pid > 0 {
                    let u = sink.ensure_process_comm(pid, "");
                    if uid > 0 {
                        sink.update_process_uid(u, uid);
                    }
                    Some(u)
                } else {
                    None
                };
                let utid = match (tid > 0, upid) {
                    (true, Some(u)) => Some(sink.ensure_thread(tid, u, "")),
                    _ => None,
                };
                if ts > MIN_VALID_TRACE_TS_NS {
                    sink.observe_ts(ts);
                }
                sink.push_log(AndroidLogRecord {
                    ts,
                    upid,
                    utid,
                    pid,
                    tid,
                    prio,
                    tag,
                    msg,
                })?;
            }
        }
        Ok(())
    }

    fn decode_frame_timeline(
        &mut self,
        buf: &[u8],
        ts_ns: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            match field.number {
                1 | 2 | 3 | 4 => {
                    let is_expected = field.number == 1 || field.number == 3;
                    let is_display = field.number == 1 || field.number == 2;
                    let mut fr = field.reader();
                    let mut cookie = 0i64;
                    let mut pid = 0i32;
                    let mut layer = String::new();
                    let mut display_token = 0i64;
                    let mut surface_token = 0i64;
                    let mut present_type = 0i32;
                    let mut on_time_finish = true;
                    let mut gpu_comp = false;
                    let mut jank_type = 0i32;
                    while let Some(ff) = fr.next_field()? {
                        if is_display {
                            // ExpectedDisplayFrameStart (1): cookie=1, token=2, pid=3
                            // ActualDisplayFrameStart (2):   cookie=1, token=2, pid=3,
                            //   present_type=4, on_time_finish=5, gpu_composition=6, jank_type=7
                            match ff.number {
                                1 => cookie = ff.as_i64(),
                                2 => display_token = ff.as_i64(),
                                3 => pid = ff.as_i32(),
                                4 if !is_expected => present_type = ff.as_i32(),
                                5 if !is_expected => on_time_finish = ff.as_bool(),
                                6 if !is_expected => gpu_comp = ff.as_bool(),
                                7 if !is_expected => jank_type = ff.as_i32(),
                                _ => {}
                            }
                        } else {
                            // ExpectedSurfaceFrameStart (3): cookie=1, token=2,
                            //   display_frame_token=3, pid=4, layer_name=5
                            // ActualSurfaceFrameStart (4):   cookie=1, token=2,
                            //   display_frame_token=3, pid=4, layer_name=5,
                            //   present_type=6, on_time_finish=7, gpu_composition=8, jank_type=9
                            match ff.number {
                                1 => cookie = ff.as_i64(),
                                2 => surface_token = ff.as_i64(),
                                3 => display_token = ff.as_i64(),
                                4 => pid = ff.as_i32(),
                                5 => layer = ff.as_str().to_string(),
                                6 if !is_expected => present_type = ff.as_i32(),
                                7 if !is_expected => on_time_finish = ff.as_bool(),
                                8 if !is_expected => gpu_comp = ff.as_bool(),
                                9 if !is_expected => jank_type = ff.as_i32(),
                                _ => {}
                            }
                        }
                    }
                    self.pending_frames.insert(
                        cookie,
                        PendingFrameEvent {
                            ts: ts_ns,
                            pid,
                            layer_name: layer,
                            display_frame_token: display_token,
                            surface_frame_token: surface_token,
                            is_expected,
                            is_display_frame: is_display,
                            present_type: present_type_label(present_type).to_string(),
                            jank_type,
                            on_time_finish,
                            gpu_composition: gpu_comp,
                        },
                    );
                }
                5 => {
                    // FrameEnd
                    let mut fr = field.reader();
                    let mut cookie = 0i64;
                    while let Some(ff) = fr.next_field()? {
                        if ff.number == 1 {
                            cookie = ff.as_i64();
                        }
                    }
                    if let Some(ev) = self.pending_frames.remove(&cookie) {
                        let upid = if ev.pid > 0 {
                            let u = sink.ensure_process_comm(ev.pid, "");
                            if !ev.layer_name.is_empty() {
                                sink.update_process_from_layer(u, &ev.layer_name);
                            }
                            Some(u)
                        } else {
                            None
                        };
                        let dur = (ts_ns - ev.ts).max(0);
                        let is_jank = !ev.is_expected
                            && is_effective_frame_jank(ev.jank_type, &ev.present_type, dur);
                        let jank_label = if is_real_jank_type(ev.jank_type) {
                            decode_jank_type_label(ev.jank_type)
                        } else if ev.present_type == "DROPPED" {
                            String::from("DroppedFrame")
                        } else if ev.present_type == "LATE" && dur > 16_666_667 {
                            String::from("LatePresent")
                        } else if is_non_animating_only(ev.jank_type) {
                            String::from("NonAnimating")
                        } else if ev.jank_type == 1 {
                            String::from("None")
                        } else {
                            String::from("Unspecified")
                        };
                        sink.push_frame(FrameTimelineRecord {
                            ts: ev.ts,
                            dur,
                            upid,
                            pid: ev.pid,
                            layer_name: ev.layer_name,
                            display_frame_token: ev.display_frame_token,
                            surface_frame_token: ev.surface_frame_token,
                            is_expected: ev.is_expected,
                            is_display_frame: ev.is_display_frame,
                            present_type: ev.present_type,
                            jank_type: ev.jank_type,
                            jank_label,
                            on_time_finish: ev.on_time_finish,
                            gpu_composition: ev.gpu_composition,
                        })?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn decode_profile_packet(
        &mut self,
        buf: &[u8],
        ts_ns: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut continued = false;
        while let Some(field) = r.next_field()? {
            match field.number {
                1 => {
                    let (iid, s) = decode_iid_string(field.as_bytes())?;
                    self.profile_scratch.strings.insert(iid, s);
                }
                3 => {
                    let mut fr = field.reader();
                    let mut iid = 0u64;
                    let mut fn_id = 0u64;
                    while let Some(ff) = fr.next_field()? {
                        match ff.number {
                            1 => iid = ff.as_u64(),
                            2 => fn_id = ff.as_u64(),
                            _ => {}
                        }
                    }
                    if iid != 0 {
                        self.profile_scratch.frames.insert(iid, fn_id);
                    }
                }
                4 => {
                    let mut cr = field.reader();
                    let mut iid = 0u64;
                    let mut fids = Vec::new();
                    while let Some(cf) = cr.next_field()? {
                        match cf.number {
                            1 => iid = cf.as_u64(),
                            2 => match cf.wire_type {
                                crate::parser::proto_wire::WireType::LengthDelimited => {
                                    fids.extend(decode_packed_varints(cf.as_bytes()));
                                }
                                _ => fids.push(cf.as_u64()),
                            },
                            _ => {}
                        }
                    }
                    if iid != 0 {
                        self.profile_scratch.callstacks.insert(iid, fids);
                    }
                }
                5 => {
                    let mut pr = field.reader();
                    let mut pid = 0i32;
                    let mut samples: Vec<(u64, i64, i64)> = Vec::new();
                    while let Some(pf) = pr.next_field()? {
                        match pf.number {
                            1 => pid = pf.as_i32(),
                            3 => {
                                let mut sr = pf.reader();
                                let mut cid = 0u64;
                                let mut alloc = 0i64;
                                let mut freed = 0i64;
                                while let Some(sf) = sr.next_field()? {
                                    match sf.number {
                                        1 => cid = sf.as_u64(),
                                        2 => alloc = sf.as_i64(),
                                        3 => freed = sf.as_i64(),
                                        _ => {}
                                    }
                                }
                                samples.push((cid, alloc, freed));
                            }
                            _ => {}
                        }
                    }
                    if pid > 0 {
                        let upid = sink.ensure_process_comm(pid, "");
                        for (cid, alloc, freed) in samples {
                            let net = (alloc - freed).max(alloc.max(0));
                            let key = self.materialize_profile_callstack(cid);
                            sink.push_callstack_sample(CallstackSampleRecord {
                                ts: ts_ns,
                                upid,
                                utid: None,
                                source_type: String::from("heapprofd"),
                                callstack_key: key,
                                self_count: 1,
                                self_bytes: net,
                            })?;
                        }
                    }
                }
                6 => continued = field.as_bool(),
                _ => {}
            }
        }
        if !continued {
            self.profile_scratch = ProfileScratch::default();
        }
        Ok(())
    }

    fn materialize_profile_callstack(&self, cid: u64) -> String {
        let frames = match self.profile_scratch.callstacks.get(&cid) {
            Some(f) => f,
            None => return format!("callstack_{cid}"),
        };
        let mut names = Vec::with_capacity(frames.len());
        for fid in frames {
            let fn_id = self.profile_scratch.frames.get(fid).copied().unwrap_or(0);
            let name = self
                .profile_scratch
                .strings
                .get(&fn_id)
                .map(|s| s.as_str())
                .unwrap_or("unknown");
            names.push(name);
        }
        names.join(";")
    }

    fn decode_heap_graph(&mut self, buf: &[u8], sink: &mut IngestSink<'_>) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        let mut pid = 0i32;
        let mut continued = false;
        let mut raw_objects: Vec<&[u8]> = Vec::new();
        let mut raw_types: Vec<&[u8]> = Vec::new();
        let mut raw_fields: Vec<&[u8]> = Vec::new();
        let mut raw_roots: Vec<&[u8]> = Vec::new();

        while let Some(field) = r.next_field()? {
            match field.number {
                1 => pid = field.as_i32(),
                2 => raw_roots.push(field.as_bytes()),
                4 => raw_fields.push(field.as_bytes()),
                5 => continued = field.as_bool(),
                7 => raw_objects.push(field.as_bytes()),
                9 => raw_types.push(field.as_bytes()),
                _ => {}
            }
        }

        if pid <= 0 {
            return Ok(());
        }
        let upid = sink.ensure_process_comm(pid, "");
        let scratch = self.heap_scratch.entry(pid).or_default();

        for tb in raw_types {
            let mut tr = ProtoReader::new(tb);
            let mut id = 0u64;
            let mut cname = String::new();
            while let Some(tf) = tr.next_field()? {
                match tf.number {
                    1 => id = tf.as_u64(),
                    2 => cname = tf.as_str().to_string(),
                    _ => {}
                }
            }
            if id != 0 {
                scratch.types.insert(id, cname);
            }
        }
        for fb in raw_fields {
            let (iid, name) = decode_iid_string(fb)?;
            if iid != 0 {
                scratch.field_names.insert(iid, name);
            }
        }
        for rb in raw_roots {
            let mut rr = ProtoReader::new(rb);
            let mut ids = Vec::new();
            let mut rtype = 0u32;
            while let Some(rf) = rr.next_field()? {
                match rf.number {
                    1 => match rf.wire_type {
                        crate::parser::proto_wire::WireType::LengthDelimited => {
                            ids.extend(decode_packed_varints(rf.as_bytes()));
                        }
                        _ => ids.push(rf.as_u64()),
                    },
                    2 => rtype = rf.as_u32(),
                    _ => {}
                }
            }
            let label = heap_root_type_label(rtype).to_string();
            for oid in ids {
                scratch.roots.insert(oid, label.clone());
            }
        }

        for ob in raw_objects {
            let mut or = ProtoReader::new(ob);
            let mut obj_id = 0u64;
            let mut type_id = 0u64;
            let mut self_size = 0i64;
            let mut ref_fields = Vec::new();
            let mut ref_objs = Vec::new();
            while let Some(of) = or.next_field()? {
                match of.number {
                    1 => obj_id = of.as_u64(),
                    2 => type_id = of.as_u64(),
                    3 => self_size = of.as_i64(),
                    5 => match of.wire_type {
                        crate::parser::proto_wire::WireType::LengthDelimited => {
                            ref_fields.extend(decode_packed_varints(of.as_bytes()));
                        }
                        _ => ref_fields.push(of.as_u64()),
                    },
                    6 => match of.wire_type {
                        crate::parser::proto_wire::WireType::LengthDelimited => {
                            ref_objs.extend(decode_packed_varints(of.as_bytes()));
                        }
                        _ => ref_objs.push(of.as_u64()),
                    },
                    _ => {}
                }
            }
            if obj_id == 0 {
                continue;
            }
            let class_name = scratch
                .types
                .get(&type_id)
                .cloned()
                .unwrap_or_else(|| format!("class_{type_id}"));
            let root_type = scratch.roots.get(&obj_id).cloned();
            sink.push_heap_object(HeapGraphObjectRecord {
                upid,
                graph_object_id: obj_id as i64,
                class_name,
                self_size,
                root_type,
            })?;
            for (i, target_id) in ref_objs.into_iter().enumerate() {
                if target_id == 0 {
                    continue;
                }
                let fid = ref_fields.get(i).copied().unwrap_or(0);
                let fname = scratch
                    .field_names
                    .get(&fid)
                    .map(|s| s.as_str())
                    .unwrap_or("ref");
                let fname_id = sink.arena.intern(fname);
                sink.push_heap_ref(HeapGraphReferenceRecord {
                    upid,
                    owner_object_id: obj_id as i64,
                    owned_object_id: target_id as i64,
                    field_name_id: fname_id,
                })?;
            }
        }

        if !continued {
            self.heap_scratch.remove(&pid);
        }
        Ok(())
    }

    fn decode_trace_stats(&mut self, buf: &[u8]) -> EngineResult<()> {
        let mut r = ProtoReader::new(buf);
        while let Some(field) = r.next_field()? {
            if field.number == 1 {
                let mut br = field.reader();
                while let Some(bf) = br.next_field()? {
                    if bf.number == 10 {
                        self.packets_lost = self.packets_lost.saturating_add(bf.as_i64());
                    }
                }
            }
        }
        Ok(())
    }

    fn push_pending_slice(
        &mut self,
        mut ev: PendingSliceEvent,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        ev.seq_order = self.next_slice_seq;
        self.next_slice_seq = self.next_slice_seq.wrapping_add(1);
        if ev.ts > self.max_seen_slice_ts {
            self.max_seen_slice_ts = ev.ts;
        }
        self.pending_slice_events.push(ev);
        if self.pending_slice_events.len() >= self.next_slice_flush_at {
            // Retain a strict 10s reorder watermark during intermediate flushes so out-of-order
            // per-CPU ftrace B/E pairs stay intact until finish(). Only step down to 1s under an
            // extreme single-window burst (> 600K events).
            let watermark = if self.pending_slice_events.len() >= EMERGENCY_PENDING_CAP {
                EMERGENCY_WATERMARK_NS
            } else {
                WATERMARK_NS
            };
            let cutoff = self.max_seen_slice_ts.saturating_sub(watermark);
            if cutoff > MIN_VALID_TRACE_TS_NS {
                self.replay_slice_events(Some(cutoff), MAX_INTERMEDIATE_SPAN_NS, sink)?;
            }
            if self.pending_slice_events.len() >= MAX_PENDING_SLICE_EVENTS {
                self.next_slice_flush_at = self.pending_slice_events.len().saturating_add(50_000);
            } else {
                self.next_slice_flush_at = MAX_PENDING_SLICE_EVENTS;
            }
            sink.flush_all()?;
        }
        Ok(())
    }

    fn push_pending_async(
        &mut self,
        ev: PendingAsyncEvent,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        if ev.ts > self.max_seen_async_ts {
            self.max_seen_async_ts = ev.ts;
        }
        self.pending_async_events.push(ev);
        if self.pending_async_events.len() >= self.next_async_flush_at {
            let watermark = if self.pending_async_events.len() >= EMERGENCY_PENDING_CAP {
                EMERGENCY_WATERMARK_NS
            } else {
                WATERMARK_NS
            };
            let cutoff = self.max_seen_async_ts.saturating_sub(watermark);
            if cutoff > MIN_VALID_TRACE_TS_NS {
                self.replay_async_events(Some(cutoff), MAX_INTERMEDIATE_SPAN_NS, sink)?;
            }
            if self.pending_async_events.len() >= MAX_PENDING_ASYNC_EVENTS {
                self.next_async_flush_at = self.pending_async_events.len().saturating_add(50_000);
            } else {
                self.next_async_flush_at = MAX_PENDING_ASYNC_EVENTS;
            }
            sink.flush_all()?;
        }
        Ok(())
    }

    fn push_pending_sched(
        &mut self,
        ev: PendingSchedEvent,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        if ev.ts > self.max_seen_sched_ts {
            self.max_seen_sched_ts = ev.ts;
        }
        self.pending_sched_events.push(ev);
        if self.pending_sched_events.len() >= self.next_sched_flush_at {
            let watermark = if self.pending_sched_events.len() >= EMERGENCY_PENDING_CAP {
                EMERGENCY_WATERMARK_NS
            } else {
                WATERMARK_NS
            };
            let cutoff = self.max_seen_sched_ts.saturating_sub(watermark);
            if cutoff > MIN_VALID_TRACE_TS_NS {
                self.replay_sched_events(Some(cutoff), MAX_INTERMEDIATE_SPAN_NS, sink)?;
            }
            if self.pending_sched_events.len() >= MAX_PENDING_SCHED_EVENTS {
                self.next_sched_flush_at = self.pending_sched_events.len().saturating_add(50_000);
            } else {
                self.next_sched_flush_at = MAX_PENDING_SCHED_EVENTS;
            }
            sink.flush_all()?;
        }
        Ok(())
    }

    fn replay_slice_events(
        &mut self,
        cutoff_ts: Option<i64>,
        max_allowed_dur: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut events = std::mem::take(&mut self.pending_slice_events);
        if events.is_empty() {
            return Ok(());
        }
        events.sort_unstable_by_key(|e| (e.ts, e.track_id, e.seq_order));
        let mut deferred: Vec<PendingSliceEvent> = Vec::new();
        for ev in events.drain(..) {
            if let Some(cut) = cutoff_ts {
                if ev.ts > cut {
                    deferred.push(ev);
                    continue;
                }
            }
            match ev.kind {
                SLICE_KIND_BEGIN => {
                    let is_guarded = ev.name_id != 0
                        && is_guarded_ui_slice_name(sink.arena.resolve(ev.name_id));
                    let mut stale_to_emit: Option<OpenSlice> = None;
                    {
                        let stack = self.slice_stacks.entry(ev.track_id).or_default();
                        if is_guarded {
                            // If the same guarded UI slice reopened without closing its older
                            // instance, close the stale ancestor as incomplete (dur = 0).
                            if let Some(pos) = stack.iter().position(|s| s.name_id == ev.name_id) {
                                let stale = stack.remove(pos);
                                for entry in &mut stack[pos..] {
                                    entry.depth = entry.depth.saturating_sub(1).max(0);
                                    if entry.parent_id == Some(stale.id) {
                                        entry.parent_id = stale.parent_id;
                                    }
                                }
                                stale_to_emit = Some(stale);
                            }
                        }
                        let parent_id = stack.last().map(|s| s.id);
                        let depth = stack.len() as i32;
                        stack.push(OpenSlice {
                            id: ev.slice_id,
                            track_id: ev.track_id,
                            ts: ev.ts,
                            depth,
                            name_id: ev.name_id,
                            category_id: ev.category_id,
                            arg_set_id: if ev.arg_set_id >= 0 {
                                Some(ev.arg_set_id)
                            } else {
                                None
                            },
                            parent_id,
                            utid: if ev.utid >= 0 { Some(ev.utid) } else { None },
                            upid: if ev.upid >= 0 { Some(ev.upid) } else { None },
                            child_dur_sum: 0,
                        });
                    }
                    if let Some(stale) = stale_to_emit {
                        sink.push_slice(SliceRecord {
                            id: stale.id,
                            track_id: stale.track_id,
                            ts: stale.ts,
                            dur: 0,
                            depth: stale.depth,
                            name_id: stale.name_id,
                            category_id: stale.category_id,
                            arg_set_id: stale.arg_set_id,
                            parent_id: stale.parent_id,
                            utid: stale.utid,
                            upid: stale.upid,
                            self_dur: 0,
                            is_incomplete: true,
                        })?;
                    }
                }
                SLICE_KIND_END => {
                    let popped = match self.slice_stacks.get_mut(&ev.track_id) {
                        Some(stack) => {
                            if let Some(top) = stack.last() {
                                if ev.ts >= top.ts {
                                    stack.pop()
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        None => None,
                    };
                    if let Some(open) = popped {
                        let raw_dur = ev.ts.saturating_sub(open.ts);
                        if raw_dur < 0 || raw_dur > max_allowed_dur {
                            continue;
                        }
                        let is_phantom_ui = raw_dur > STALE_UI_SLICE_MAX_NS
                            && is_guarded_ui_slice_name(sink.arena.resolve(open.name_id))
                            && open.child_dur_sum.saturating_mul(2) < raw_dur;
                        if is_phantom_ui {
                            sink.push_slice(SliceRecord {
                                id: open.id,
                                track_id: open.track_id,
                                ts: open.ts,
                                dur: 0,
                                depth: open.depth,
                                name_id: open.name_id,
                                category_id: open.category_id,
                                arg_set_id: open.arg_set_id,
                                parent_id: open.parent_id,
                                utid: open.utid,
                                upid: open.upid,
                                self_dur: 0,
                                is_incomplete: true,
                            })?;
                            continue;
                        }
                        let self_dur = (raw_dur - open.child_dur_sum).max(0);
                        if let Some(parent) = self
                            .slice_stacks
                            .get_mut(&ev.track_id)
                            .and_then(|s| s.last_mut())
                        {
                            parent.child_dur_sum = parent.child_dur_sum.saturating_add(raw_dur);
                        }
                        sink.push_slice(SliceRecord {
                            id: open.id,
                            track_id: open.track_id,
                            ts: open.ts,
                            dur: raw_dur,
                            depth: open.depth,
                            name_id: open.name_id,
                            category_id: open.category_id,
                            arg_set_id: open.arg_set_id,
                            parent_id: open.parent_id,
                            utid: open.utid,
                            upid: open.upid,
                            self_dur,
                            is_incomplete: false,
                        })?;
                    }
                }
                _ => {
                    let depth = self
                        .slice_stacks
                        .get(&ev.track_id)
                        .map(|s| s.len() as i32)
                        .unwrap_or(0);
                    let parent_id = self
                        .slice_stacks
                        .get(&ev.track_id)
                        .and_then(|s| s.last().map(|p| p.id));
                    sink.push_slice(SliceRecord {
                        id: ev.slice_id,
                        track_id: ev.track_id,
                        ts: ev.ts,
                        dur: 0,
                        depth,
                        name_id: ev.name_id,
                        category_id: ev.category_id,
                        arg_set_id: if ev.arg_set_id >= 0 {
                            Some(ev.arg_set_id)
                        } else {
                            None
                        },
                        parent_id,
                        utid: if ev.utid >= 0 { Some(ev.utid) } else { None },
                        upid: if ev.upid >= 0 { Some(ev.upid) } else { None },
                        self_dur: 0,
                        is_incomplete: false,
                    })?;
                }
            }
        }
        deferred.shrink_to(STAGING_SHRINK_CAP);
        if deferred.is_empty() {
            events.shrink_to(STAGING_SHRINK_CAP);
            self.pending_slice_events = events;
        } else {
            drop(events);
            self.pending_slice_events = deferred;
        }
        Ok(())
    }

    fn replay_async_events(
        &mut self,
        cutoff_ts: Option<i64>,
        max_allowed_dur: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut events = std::mem::take(&mut self.pending_async_events);
        if events.is_empty() {
            return Ok(());
        }
        events.sort_unstable_by_key(|e| (e.track_id, e.cookie_hash, e.ts, e.is_start));
        let mut deferred: Vec<PendingAsyncEvent> = Vec::new();
        for ev in events.drain(..) {
            if let Some(cut) = cutoff_ts {
                if ev.ts > cut {
                    deferred.push(ev);
                    continue;
                }
            }
            let key = (ev.track_id, ev.cookie_hash);
            if ev.is_start != 0 {
                let sid = sink.next_slice_id();
                self.async_stacks.entry(key).or_default().push(OpenSlice {
                    id: sid,
                    track_id: ev.track_id,
                    ts: ev.ts,
                    depth: 0,
                    name_id: ev.name_id,
                    category_id: ev.category_id,
                    arg_set_id: None,
                    parent_id: None,
                    utid: Some(ev.utid),
                    upid: Some(ev.upid),
                    child_dur_sum: 0,
                });
            } else {
                let popped = match self.async_stacks.get_mut(&key) {
                    Some(stack) => {
                        if let Some(top) = stack.last() {
                            if ev.ts >= top.ts {
                                stack.pop()
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                if let Some(open) = popped {
                    let raw_dur = ev.ts.saturating_sub(open.ts);
                    if raw_dur < 0 || raw_dur > max_allowed_dur {
                        continue;
                    }
                    sink.push_slice(SliceRecord {
                        id: open.id,
                        track_id: open.track_id,
                        ts: open.ts,
                        dur: raw_dur,
                        depth: 0,
                        name_id: open.name_id,
                        category_id: open.category_id,
                        arg_set_id: None,
                        parent_id: None,
                        utid: open.utid,
                        upid: open.upid,
                        self_dur: raw_dur,
                        is_incomplete: false,
                    })?;
                }
            }
        }
        deferred.shrink_to(STAGING_SHRINK_CAP);
        if deferred.is_empty() {
            events.shrink_to(STAGING_SHRINK_CAP);
            self.pending_async_events = events;
        } else {
            drop(events);
            self.pending_async_events = deferred;
        }
        Ok(())
    }

    fn replay_sched_events(
        &mut self,
        cutoff_ts: Option<i64>,
        max_allowed_dur: i64,
        sink: &mut IngestSink<'_>,
    ) -> EngineResult<()> {
        let mut events = std::mem::take(&mut self.pending_sched_events);
        if events.is_empty() {
            return Ok(());
        }
        events.sort_unstable_by_key(|e| (e.ts, e.cpu, e.kind));
        let mut deferred: Vec<PendingSchedEvent> = Vec::new();
        for ev in events.drain(..) {
            if let Some(cut) = cutoff_ts {
                if ev.ts > cut {
                    deferred.push(ev);
                    continue;
                }
            }
            if ev.ts < MIN_VALID_TRACE_TS_NS {
                continue;
            }
            if ev.kind == SCHED_KIND_WAKING {
                let wakee_utid = ev.next_utid;
                if wakee_utid <= 0 {
                    continue;
                }
                let waker = if ev.prev_utid > 0 {
                    Some(ev.prev_utid)
                } else {
                    None
                };
                if let Some(prev) = self.active_state.insert(
                    wakee_utid,
                    PendingThreadState {
                        ts: ev.ts,
                        state: ThreadStateKind::Runnable,
                        io_wait: 0,
                        waker_utid: waker,
                    },
                ) {
                    if prev.ts >= MIN_VALID_TRACE_TS_NS && ev.ts > prev.ts {
                        let dur = ev.ts.saturating_sub(prev.ts);
                        if dur > 0 && dur <= max_allowed_dur {
                            sink.push_thread_state(ThreadStateRecord {
                                ts: prev.ts,
                                dur,
                                utid: wakee_utid,
                                cpu: -1,
                                state: prev.state,
                                io_wait: prev.io_wait,
                                blocked_function_id: 0,
                                waker_utid: prev.waker_utid,
                            })?;
                        }
                    }
                }
                if let Some(src) = waker {
                    self.pending_wakers.insert(wakee_utid, src);
                }
            } else {
                let end_kind = ThreadStateKind::from_kernel_prev_state(ev.prev_state);
                if let Some(prev) = self.active_sched.remove(&ev.cpu) {
                    if prev.ts >= MIN_VALID_TRACE_TS_NS && ev.ts > prev.ts {
                        let dur = ev.ts.saturating_sub(prev.ts);
                        if dur > 0 && dur <= max_allowed_dur {
                            let end_state_id = sink.arena.intern(end_kind.as_str());
                            sink.push_sched(SchedRecord {
                                ts: prev.ts,
                                dur,
                                cpu: ev.cpu,
                                utid: prev.utid,
                                end_state_id,
                                prio: prev.prio,
                            })?;
                            sink.push_thread_state(ThreadStateRecord {
                                ts: prev.ts,
                                dur,
                                utid: prev.utid,
                                cpu: ev.cpu,
                                state: ThreadStateKind::Running,
                                io_wait: 0,
                                blocked_function_id: 0,
                                waker_utid: None,
                            })?;
                        }
                    }
                    if ev.prev_utid <= 0 {
                        self.active_state.insert(
                            prev.utid,
                            PendingThreadState {
                                ts: ev.ts,
                                state: end_kind,
                                io_wait: if end_kind == ThreadStateKind::UninterruptibleSleep {
                                    1
                                } else {
                                    0
                                },
                                waker_utid: None,
                            },
                        );
                    }
                }
                if ev.prev_utid > 0 {
                    self.active_state.insert(
                        ev.prev_utid,
                        PendingThreadState {
                            ts: ev.ts,
                            state: end_kind,
                            io_wait: if end_kind == ThreadStateKind::UninterruptibleSleep {
                                1
                            } else {
                                0
                            },
                            waker_utid: None,
                        },
                    );
                }
                if ev.next_utid > 0 {
                    if let Some(wait) = self.active_state.remove(&ev.next_utid) {
                        if wait.ts >= MIN_VALID_TRACE_TS_NS && ev.ts > wait.ts {
                            let dur = ev.ts.saturating_sub(wait.ts);
                            if dur > 0 && dur <= max_allowed_dur {
                                sink.push_thread_state(ThreadStateRecord {
                                    ts: wait.ts,
                                    dur,
                                    utid: ev.next_utid,
                                    cpu: ev.cpu,
                                    state: wait.state,
                                    io_wait: wait.io_wait,
                                    blocked_function_id: 0,
                                    waker_utid: wait
                                        .waker_utid
                                        .or_else(|| self.pending_wakers.remove(&ev.next_utid)),
                                })?;
                            }
                        }
                    }
                    self.active_sched.insert(
                        ev.cpu,
                        PendingSched {
                            ts: ev.ts,
                            utid: ev.next_utid,
                            prio: ev.prio,
                        },
                    );
                }
            }
        }
        deferred.shrink_to(STAGING_SHRINK_CAP);
        if deferred.is_empty() {
            events.shrink_to(STAGING_SHRINK_CAP);
            self.pending_sched_events = events;
        } else {
            drop(events);
            self.pending_sched_events = deferred;
        }
        Ok(())
    }

    /// Chronologically replays all buffered events, marks unclosed slices with `dur = 0` and
    /// `is_incomplete = true` (NEVER fabricating `end_ts - open.ts`), drops dangling EOF sched/state
    /// entries, and releases all temporary scratch buffers.
    pub fn finish(&mut self, sink: &mut IngestSink<'_>) -> EngineResult<()> {
        let trace_span = if sink.max_ts > sink.min_ts && sink.min_ts >= MIN_VALID_TRACE_TS_NS {
            sink.max_ts.saturating_sub(sink.min_ts)
        } else {
            MAX_INTERMEDIATE_SPAN_NS
        };

        self.replay_slice_events(None, trace_span, sink)?;
        self.replay_async_events(None, trace_span, sink)?;
        self.replay_sched_events(None, trace_span, sink)?;

        let stacks = std::mem::take(&mut self.slice_stacks);
        for (_, mut stack) in stacks {
            while let Some(open) = stack.pop() {
                sink.push_slice(SliceRecord {
                    id: open.id,
                    track_id: open.track_id,
                    ts: open.ts,
                    dur: 0,
                    depth: open.depth,
                    name_id: open.name_id,
                    category_id: open.category_id,
                    arg_set_id: open.arg_set_id,
                    parent_id: open.parent_id,
                    utid: open.utid,
                    upid: open.upid,
                    self_dur: 0,
                    is_incomplete: true,
                })?;
            }
        }
        let async_stacks = std::mem::take(&mut self.async_stacks);
        for (_, mut stack) in async_stacks {
            while let Some(open) = stack.pop() {
                sink.push_slice(SliceRecord {
                    id: open.id,
                    track_id: open.track_id,
                    ts: open.ts,
                    dur: 0,
                    depth: 0,
                    name_id: open.name_id,
                    category_id: open.category_id,
                    arg_set_id: open.arg_set_id,
                    parent_id: None,
                    utid: open.utid,
                    upid: open.upid,
                    self_dur: 0,
                    is_incomplete: true,
                })?;
            }
        }

        log::info!(
            "PerfettoDecoder finish: compact_sched_switch={} legacy_sched_switch={} scheds_flushed={}",
            self.compact_switch_decoded,
            self.legacy_switch_decoded,
            sink.scheds_flushed.saturating_add(0)
        );

        // Release all temporary scratch memory immediately after EOF replay.
        self.pending_slice_events.clear();
        self.pending_slice_events.shrink_to_fit();
        self.pending_async_events.clear();
        self.pending_async_events.shrink_to_fit();
        self.pending_sched_events.clear();
        self.pending_sched_events.shrink_to_fit();
        self.next_slice_flush_at = MAX_PENDING_SLICE_EVENTS;
        self.next_async_flush_at = MAX_PENDING_ASYNC_EVENTS;
        self.next_sched_flush_at = MAX_PENDING_SCHED_EVENTS;
        self.active_sched.clear();
        self.active_sched.shrink_to_fit();
        self.active_state.clear();
        self.active_state.shrink_to_fit();
        self.pending_wakers.clear();
        self.pending_wakers.shrink_to_fit();
        self.open_flows.clear();
        self.open_flows.shrink_to_fit();
        self.pending_binders.clear();
        self.pending_binders.shrink_to_fit();
        self.pending_frames.clear();
        self.pending_frames.shrink_to_fit();
        self.intern_by_seq.clear();
        self.intern_by_seq.shrink_to_fit();
        self.track_uuid_to_id.clear();
        self.track_uuid_to_id.shrink_to_fit();
        self.track_uuid_owner.clear();
        self.track_uuid_owner.shrink_to_fit();
        self.heap_scratch.clear();
        self.heap_scratch.shrink_to_fit();
        self.profile_scratch.strings.clear();
        self.profile_scratch.strings.shrink_to_fit();
        self.profile_scratch.frames.clear();
        self.profile_scratch.frames.shrink_to_fit();
        self.profile_scratch.callstacks.clear();
        self.profile_scratch.callstacks.shrink_to_fit();
        self.last_sched_tid = 0;
        self.last_sched_utid = 0;
        self.last_atrace_key = (0, 0);
        self.last_atrace_val = (0, 0, 0);
        self.last_track_uuid = 0;
        self.last_track_id = 0;
        self.last_track_owner = (None, None);
        Ok(())
    }
}

fn decode_iid_string(buf: &[u8]) -> EngineResult<(u64, String)> {
    let mut r = ProtoReader::new(buf);
    let mut iid = 0u64;
    let mut s = String::new();
    while let Some(field) = r.next_field()? {
        match field.number {
            1 => iid = field.as_u64(),
            2 => s = field.as_str().to_string(),
            _ => {}
        }
    }
    Ok((iid, s))
}

fn present_type_label(code: i32) -> &'static str {
    match code {
        1 => "ON_TIME",
        2 => "LATE",
        3 => "EARLY",
        4 => "DROPPED",
        5 => "UNKNOWN",
        _ => "UNSPECIFIED",
    }
}

fn heap_root_type_label(code: u32) -> &'static str {
    match code {
        1 => "ROOT_UNKNOWN",
        2 => "ROOT_JNI_GLOBAL",
        3 => "ROOT_JNI_LOCAL",
        4 => "ROOT_JAVA_FRAME",
        5 => "ROOT_NATIVE_STACK",
        6 => "ROOT_STICKY_CLASS",
        7 => "ROOT_THREAD_BLOCK",
        8 => "ROOT_MONITOR_USED",
        9 => "ROOT_THREAD_OBJECT",
        _ => "ROOT_OTHER",
    }
}
