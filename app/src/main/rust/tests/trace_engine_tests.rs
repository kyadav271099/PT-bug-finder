//! Integration test suite for the **PT bug finder** Rust Core Trace Engine.
//!
//! Builds a realistic synthetic `.perfetto-trace` protobuf stream whose field
//! tags match `src/parser/perfetto_decoder.rs` 1:1, exercising:
//! - Streaming page-aligned `mmap` ingestion (`ingest_from_path`)
//! - R-Tree accelerated viewport serialization (`export_viewport_into`)
//! - PerfettoSQL queries, Pivot Table aggregation, and Flamegraph layout
//! - Parallel (`rayon`) deterministic bug & optimization scoring
//! - `onTrimMemory` cache shrinking (`shrink_memory`)
//! - Clipboard & detached-FD report exports across every `ExportFormat`
//!
//! Zero `.unwrap()` / `.expect()` calls are used on fallible paths.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::io::IntoRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use ptbugfinder_rust::analyzer::bug_finder::analyze_trace;
use ptbugfinder_rust::db::TraceDatabase;
use ptbugfinder_rust::export::{export_to_fd, generate_copy_payload, ExportFormat, ExportOptions};
use ptbugfinder_rust::flamegraph::build_flamegraph;
use ptbugfinder_rust::models::{
    EngineError, EngineResult, FlamegraphRequest, ParseProgress, PivotRequest, RuntimeMemoryBudget,
};
use ptbugfinder_rust::parser::{detect_format, ingest_from_path};
use ptbugfinder_rust::query::{compute_pivot, get_preset_sql, list_processes, run_sql};
use ptbugfinder_rust::viewport_bridge::{
    export_viewport_into, ViewportHeader, VIEWPORT_FORMAT_VERSION, VIEWPORT_MAGIC,
};

const APP_PID: i32 = 1001;
const WORKER_TID: i32 = 1002;
const SYSTEM_SERVER_PID: i32 = 500;
const BASE_TS_NS: i64 = 1_000_000_000; // 1.0 s

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Minimal zero-panic Perfetto protobuf wire encoder (matching proto_wire.rs)
// ---------------------------------------------------------------------------

fn encode_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn encode_key(out: &mut Vec<u8>, field_number: u32, wire_type: u8) {
    encode_varint(out, ((field_number as u64) << 3) | (wire_type as u64));
}

fn encode_ld_bytes(out: &mut Vec<u8>, field_number: u32, bytes: &[u8]) {
    encode_key(out, field_number, 2);
    encode_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn encode_ld_str(out: &mut Vec<u8>, field_number: u32, s: &str) {
    encode_ld_bytes(out, field_number, s.as_bytes());
}

fn encode_u64(out: &mut Vec<u8>, field_number: u32, val: u64) {
    encode_key(out, field_number, 0);
    encode_varint(out, val);
}

fn encode_i64(out: &mut Vec<u8>, field_number: u32, val: i64) {
    encode_u64(out, field_number, val as u64);
}

fn encode_i32(out: &mut Vec<u8>, field_number: u32, val: i32) {
    encode_u64(out, field_number, val as i64 as u64);
}

fn encode_bool(out: &mut Vec<u8>, field_number: u32, val: bool) {
    encode_u64(out, field_number, if val { 1 } else { 0 });
}

fn wrap_trace_packet(trace_out: &mut Vec<u8>, packet_body: &[u8]) {
    // Trace.packet = field 1 (length-delimited TracePacket)
    encode_ld_bytes(trace_out, 1, packet_body);
}

fn encode_process(pid: i32, ppid: i32, uid: i32, cmdline: &str) -> Vec<u8> {
    let mut p = Vec::new();
    encode_i32(&mut p, 1, pid);
    encode_i32(&mut p, 2, ppid);
    encode_ld_str(&mut p, 3, cmdline);
    encode_i32(&mut p, 5, uid);
    p
}

fn encode_thread(tid: i32, tgid: i32, name: &str) -> Vec<u8> {
    let mut t = Vec::new();
    encode_i32(&mut t, 1, tid);
    encode_i32(&mut t, 2, tgid);
    encode_ld_str(&mut t, 3, name);
    t
}

fn encode_ftrace_event(ts_ns: i64, pid: i32, payload_field: u32, payload: &[u8]) -> Vec<u8> {
    let mut ev = Vec::new();
    encode_i64(&mut ev, 1, ts_ns);
    encode_i32(&mut ev, 2, pid);
    encode_ld_bytes(&mut ev, payload_field, payload);
    ev
}

fn encode_atrace_print(buf: &str) -> Vec<u8> {
    let mut p = Vec::new();
    encode_ld_str(&mut p, 2, buf);
    p
}

fn encode_sched_switch(
    prev_comm: &str,
    prev_pid: i32,
    prev_prio: i32,
    prev_state: u64,
    next_comm: &str,
    next_pid: i32,
    next_prio: i32,
) -> Vec<u8> {
    let mut s = Vec::new();
    encode_ld_str(&mut s, 1, prev_comm);
    encode_i32(&mut s, 2, prev_pid);
    encode_i32(&mut s, 3, prev_prio);
    encode_u64(&mut s, 4, prev_state);
    encode_ld_str(&mut s, 5, next_comm);
    encode_i32(&mut s, 6, next_pid);
    encode_i32(&mut s, 7, next_prio);
    s
}

fn encode_binder_tx(
    debug_id: i64,
    to_proc: i32,
    to_thread: i32,
    is_reply: bool,
    code: i32,
    flags: i32,
) -> Vec<u8> {
    let mut b = Vec::new();
    encode_i64(&mut b, 1, debug_id);
    encode_i32(&mut b, 3, to_proc);
    encode_i32(&mut b, 4, to_thread);
    encode_bool(&mut b, 5, is_reply);
    encode_i32(&mut b, 6, code);
    encode_i32(&mut b, 7, flags);
    b
}

fn encode_binder_rx(debug_id: i64) -> Vec<u8> {
    let mut b = Vec::new();
    encode_i64(&mut b, 1, debug_id);
    b
}

fn encode_rss_stat(member: i32, size_bytes: i64) -> Vec<u8> {
    let mut r = Vec::new();
    encode_i32(&mut r, 3, member); // 1 = mem.rss.anon
    encode_i64(&mut r, 4, size_bytes);
    r
}

fn encode_log_entry(pid: i32, tid: i32, ts_ns: i64, prio: i32, tag: &str, msg: &str) -> Vec<u8> {
    let mut e = Vec::new();
    encode_i32(&mut e, 2, pid);
    encode_i32(&mut e, 3, tid);
    encode_i64(&mut e, 4, ts_ns);
    encode_i32(&mut e, 5, prio);
    encode_ld_str(&mut e, 6, tag);
    encode_ld_str(&mut e, 7, msg);
    e
}

fn encode_frame_start(
    cookie: i64,
    pid: i32,
    layer: &str,
    display_token: i64,
    present_type: i32,
    on_time_finish: bool,
    gpu_comp: bool,
    jank_type: i32,
) -> Vec<u8> {
    let mut f = Vec::new();
    encode_i64(&mut f, 1, cookie);
    encode_i32(&mut f, 2, pid);
    encode_ld_str(&mut f, 3, layer);
    encode_i64(&mut f, 4, display_token);
    encode_i32(&mut f, 5, present_type);
    encode_bool(&mut f, 6, on_time_finish);
    encode_bool(&mut f, 7, gpu_comp);
    encode_i32(&mut f, 8, jank_type);
    f
}

fn encode_frame_end(cookie: i64) -> Vec<u8> {
    let mut f = Vec::new();
    encode_i64(&mut f, 1, cookie);
    f
}

/// Builds a synthetic `.perfetto-trace` containing every major defect category:
/// - `ProcessTree` (`com.example.testapp`, main thread, worker thread, `system_server`)
/// - `sched_switch` context switches (including uninterruptible sleep)
/// - 180 ms main-thread `Choreographer#doFrame` `atrace` stall with nested `SQLiteStatement.execute`
/// - Monotonic `rss_stat` anon growth (+64 MiB leak slope across 5 samples)
/// - Binder IPC flood (160 outgoing calls over 1.0 s) + slow 22 ms sync main-thread Binder call
/// - 120 Hz (> 8.3 ms) and 60 Hz (> 16.6 ms) `FrameTimelineEvent` jank frames
/// - `AndroidLogPacket` entries with `FATAL EXCEPTION` and `OutOfMemoryError`
fn build_synthetic_trace() -> Vec<u8> {
    let mut trace = Vec::with_capacity(64 * 1024);

    // 1. ProcessTree packet (TracePacket field 2)
    {
        let mut pt = Vec::new();
        encode_ld_bytes(
            &mut pt,
            1,
            &encode_process(APP_PID, 1, 10245, "com.example.testapp"),
        );
        encode_ld_bytes(
            &mut pt,
            1,
            &encode_process(SYSTEM_SERVER_PID, 1, 1000, "system_server"),
        );
        encode_ld_bytes(
            &mut pt,
            2,
            &encode_thread(APP_PID, APP_PID, "com.example.testapp"),
        );
        encode_ld_bytes(
            &mut pt,
            2,
            &encode_thread(WORKER_TID, APP_PID, "WorkerThread"),
        );

        let mut pkt = Vec::new();
        encode_i64(&mut pkt, 8, BASE_TS_NS);
        encode_ld_bytes(&mut pkt, 2, &pt);
        wrap_trace_packet(&mut trace, &pkt);
    }

    // 2. FtraceEventBundle (TracePacket field 1)
    {
        let mut bundle = Vec::new();
        encode_i32(&mut bundle, 1, 0); // cpu 0

        // sched_switch events creating running + sleep intervals
        let switches: [(i64, &str, i32, u64, &str, i32); 4] = [
            (BASE_TS_NS, "swapper", 0, 0, "com.example.testapp", APP_PID),
            (
                BASE_TS_NS + 12_000_000,
                "com.example.testapp",
                APP_PID,
                2, // D state (uninterruptible sleep)
                "WorkerThread",
                WORKER_TID,
            ),
            (
                BASE_TS_NS + 28_000_000,
                "WorkerThread",
                WORKER_TID,
                1, // S state (interruptible sleep)
                "com.example.testapp",
                APP_PID,
            ),
            (
                BASE_TS_NS + 190_000_000,
                "com.example.testapp",
                APP_PID,
                1,
                "swapper",
                0,
            ),
        ];
        for (ts, prev_c, prev_p, prev_st, next_c, next_p) in switches {
            let sw = encode_sched_switch(prev_c, prev_p, 120, prev_st, next_c, next_p, 120);
            encode_ld_bytes(&mut bundle, 2, &encode_ftrace_event(ts, prev_p, 4, &sw));
        }

        // 180 ms main-thread atrace stall with nested SQLite slice (depth 2 flamegraph)
        let stall_start = BASE_TS_NS + 10_000_000;
        let sql_start = stall_start + 20_000_000;
        let sql_end = sql_start + 25_000_000;
        let stall_end = stall_start + 180_000_000;
        let atrace_events = [
            (stall_start, "B|1001|Choreographer#doFrame"),
            (sql_start, "B|1001|SQLiteStatement.execute"),
            (sql_end, "E|1001"),
            (stall_end, "E|1001"),
        ];
        for (ts, marker) in atrace_events {
            encode_ld_bytes(
                &mut bundle,
                2,
                &encode_ftrace_event(ts, APP_PID, 3, &encode_atrace_print(marker)),
            );
        }

        // Monotonic RSS anon leak slope: 64 MiB -> 128 MiB (+64 MiB > 24 MiB threshold)
        for step in 0..5i64 {
            let ts = BASE_TS_NS + step * 200_000_000;
            let bytes = (64 + step * 16) * 1024 * 1024;
            encode_ld_bytes(
                &mut bundle,
                2,
                &encode_ftrace_event(ts, APP_PID, 82, &encode_rss_stat(1, bytes)),
            );
        }

        // Binder IPC spam (160 calls over 1.0 s -> 160 tx/s) + 1 slow 22 ms sync call on main thread
        for i in 0..160i64 {
            let debug_id = 10_000 + i;
            let tx_ts = BASE_TS_NS + i * 6_000_000;
            let dur_ns = if i == 0 { 22_000_000 } else { 500_000 };
            let rx_ts = tx_ts + dur_ns;
            let tx = encode_binder_tx(debug_id, SYSTEM_SERVER_PID, SYSTEM_SERVER_PID, false, 42, 0);
            let rx = encode_binder_rx(debug_id);
            encode_ld_bytes(&mut bundle, 2, &encode_ftrace_event(tx_ts, APP_PID, 61, &tx));
            encode_ld_bytes(&mut bundle, 2, &encode_ftrace_event(rx_ts, APP_PID, 62, &rx));
        }

        let mut pkt = Vec::new();
        encode_i64(&mut pkt, 8, BASE_TS_NS);
        encode_ld_bytes(&mut pkt, 1, &bundle);
        wrap_trace_packet(&mut trace, &pkt);
    }

    // 3. FrameTimelineEvent packets (TracePacket field 76)
    //    - 120 Hz budget miss (12 ms > 8.3 ms)
    //    - 60 Hz budget miss (36 ms > 16.6 ms, AppDeadlineMissed = 8)
    let frames: [(i64, i64, i64, &str, i32); 2] = [
        (
            501,
            BASE_TS_NS + 250_000_000,
            12_000_000,
            "com.example.testapp/MainActivity#0",
            8 | 64, // AppDeadlineMissed | BufferStuffing
        ),
        (
            502,
            BASE_TS_NS + 300_000_000,
            36_000_000,
            "com.example.testapp/MainActivity#0",
            8, // AppDeadlineMissed
        ),
    ];
    for (cookie, start_ts, dur_ns, layer, jank_mask) in frames {
        // Expected display frame start/end (field 1)
        let mut exp_ev = Vec::new();
        encode_ld_bytes(
            &mut exp_ev,
            1,
            &encode_frame_start(cookie + 1000, APP_PID, layer, cookie, 1, true, false, 0),
        );
        let mut pkt_exp_start = Vec::new();
        encode_i64(&mut pkt_exp_start, 8, start_ts);
        encode_ld_bytes(&mut pkt_exp_start, 76, &exp_ev);
        wrap_trace_packet(&mut trace, &pkt_exp_start);

        let mut exp_end = Vec::new();
        encode_ld_bytes(&mut exp_end, 5, &encode_frame_end(cookie + 1000));
        let mut pkt_exp_end = Vec::new();
        encode_i64(&mut pkt_exp_end, 8, start_ts + 8_333_333);
        encode_ld_bytes(&mut pkt_exp_end, 76, &exp_end);
        wrap_trace_packet(&mut trace, &pkt_exp_end);

        // Actual display frame start/end (field 2, is_expected=0)
        let mut act_ev = Vec::new();
        encode_ld_bytes(
            &mut act_ev,
            2,
            &encode_frame_start(cookie, APP_PID, layer, cookie, 2, false, true, jank_mask),
        );
        let mut pkt_act_start = Vec::new();
        encode_i64(&mut pkt_act_start, 8, start_ts);
        encode_ld_bytes(&mut pkt_act_start, 76, &act_ev);
        wrap_trace_packet(&mut trace, &pkt_act_start);

        let mut act_end = Vec::new();
        encode_ld_bytes(&mut act_end, 5, &encode_frame_end(cookie));
        let mut pkt_act_end = Vec::new();
        encode_i64(&mut pkt_act_end, 8, start_ts + dur_ns);
        encode_ld_bytes(&mut pkt_act_end, 76, &act_end);
        wrap_trace_packet(&mut trace, &pkt_act_end);
    }

    // 4. AndroidLogPacket (TracePacket field 39)
    {
        let mut log_pkt = Vec::new();
        encode_ld_bytes(
            &mut log_pkt,
            1,
            &encode_log_entry(
                APP_PID,
                APP_PID,
                BASE_TS_NS + 450_000_000,
                7, // FATAL
                "AndroidRuntime",
                "FATAL EXCEPTION: main - java.lang.IllegalStateException in MainActivity",
            ),
        );
        encode_ld_bytes(
            &mut log_pkt,
            1,
            &encode_log_entry(
                APP_PID,
                WORKER_TID,
                BASE_TS_NS + 500_000_000,
                6, // ERROR
                "art",
                "java.lang.OutOfMemoryError: Failed to allocate 32MB bitmap buffer",
            ),
        );

        let mut pkt = Vec::new();
        encode_i64(&mut pkt, 8, BASE_TS_NS + 500_000_000);
        encode_ld_bytes(&mut pkt, 39, &log_pkt);
        wrap_trace_packet(&mut trace, &pkt);
    }

    trace
}

struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn create(prefix: &str) -> EngineResult<Self> {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), seq));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&buf[offset..offset + 4]);
    u32::from_le_bytes(b)
}

#[test]
fn synthetic_perfetto_trace_full_pipeline_end_to_end() -> EngineResult<()> {
    let work = TempWorkDir::create("ptbugfinder_it")?;
    let trace_path = work.path().join("synthetic.perfetto-trace");
    let trace_bytes = build_synthetic_trace();
    assert_eq!(
        detect_format(&trace_bytes),
        ptbugfinder_rust::models::TraceFormat::PerfettoProtobuf,
        "Synthetic trace must auto-detect as PerfettoProtobuf"
    );
    fs::write(&trace_path, &trace_bytes)?;

    // 1. Runtime memory budget must obey sysconf (never hardcoded 4096).
    let budget = RuntimeMemoryBudget::detect();
    assert!(budget.page_size >= 4096 && budget.page_size.is_power_of_two());
    assert_eq!(budget.mmap_window_bytes % budget.page_size, 0);

    // 2. Streaming mmap ingest into WAL SQLite + R-Tree DB.
    let mut db = TraceDatabase::create_or_reset(work.path(), budget)?;
    let progress = ParseProgress::new(trace_bytes.len() as u64);
    let summary = ingest_from_path(&trace_path, &mut db, budget, &progress)?;

    assert!(summary.process_count >= 2, "expected app + system_server processes");
    assert!(summary.thread_count >= 2, "expected main + worker threads");
    assert!(summary.slice_count >= 2, "expected Choreographer + SQLite slices");
    assert!(summary.sched_count >= 2, "expected sched_switch intervals");
    assert!(summary.counter_count >= 5, "expected 5 rss_stat samples");
    assert_eq!(summary.binder_count, 160, "expected 160 matched binder transactions");
    assert_eq!(summary.frame_count, 4, "expected 2 expected + 2 actual frames");
    assert_eq!(summary.log_count, 2, "expected FATAL + OOM logcat entries");

    // 3. R-Tree viewport serialization speed & binary ABI header integrity.
    let mut viewport_buf = vec![0u8; 512 * 1024];
    let t_vp = Instant::now();
    let written = export_viewport_into(
        &db.conn,
        summary.start_ts_ns,
        summary.end_ts_ns,
        5_000,
        None,
        &mut viewport_buf,
    )?;
    let vp_ms = t_vp.elapsed().as_secs_f64() * 1000.0;
    assert!(written >= std::mem::size_of::<ViewportHeader>());
    assert_eq!(read_u32_le(&viewport_buf, 0), VIEWPORT_MAGIC);
    assert_eq!(read_u32_le(&viewport_buf, 4), VIEWPORT_FORMAT_VERSION);
    let slice_count_in_buf = read_u32_le(&viewport_buf, 44);
    assert!(slice_count_in_buf >= 2, "expected >= 2 visible slices in viewport");
    assert!(vp_ms < 250.0, "R-Tree viewport query unexpectedly slow: {vp_ms:.2} ms");

    // 4. PerfettoSQL presets, destructive-SQL guard, Pivot Table, and Flamegraph.
    let procs = list_processes(&db.conn)?;
    assert!(!procs.is_empty());
    let jank_sql = get_preset_sql("android_jank_summary")
        .ok_or_else(|| EngineError::Internal("missing preset android_jank_summary".into()))?;
    let jank_qr = run_sql(&db.conn, jank_sql, 50)?;
    assert!(jank_qr.row_count >= 1, "jank summary preset should return rows");

    let rejected = run_sql(&db.conn, "DROP TABLE slice;", 10);
    assert!(matches!(rejected, Err(EngineError::InvalidQuery(_))));

    let pivot_rows = compute_pivot(
        &db.conn,
        &PivotRequest {
            group_by: "slice".into(),
            ts_start: Some(summary.start_ts_ns),
            ts_end: Some(summary.end_ts_ns),
            upid: None,
            track_ids: Vec::new(),
            sort_by: "sum".into(),
            limit: 50,
        },
    )?;
    assert!(
        pivot_rows
            .iter()
            .any(|r| r.group_key.contains("Choreographer#doFrame") && r.max_dur_ms >= 179.0),
        "pivot must report the 180 ms Choreographer#doFrame stall"
    );

    let flame = build_flamegraph(
        &db.conn,
        &FlamegraphRequest {
            source: "slice".into(),
            upid: None,
            utid: None,
            ts_start: Some(summary.start_ts_ns),
            ts_end: Some(summary.end_ts_ns),
            search: Some("sqlite".into()),
            pivot: None,
            max_depth: 16,
        },
    )?;
    assert!(flame.total_value >= 179.0);
    assert!(
        flame.nodes.iter().any(|n| n.name.contains("SQLiteStatement") && n.matched_search),
        "flamegraph search must highlight SQLiteStatement"
    );

    // 5. Parallel deterministic bug & improvement scoring.
    let report = analyze_trace(
        &db.db_path,
        budget,
        db.start_ts_ns,
        db.end_ts_ns,
        None,
        None,
        None,
    )?;
    assert!(report.health_score < 60, "expected degraded health score, got {}", report.health_score);
    assert!(report.critical_count >= 2, "expected FATAL + OOM critical findings");
    assert!(!report.top_improvements.is_empty(), "expected ranked improvement actions");

    let titles: Vec<&str> = report.findings.iter().map(|f| f.title.as_str()).collect();
    assert!(
        titles.iter().any(|t| t.contains("Choreographer#doFrame")),
        "missing main-thread stall finding: {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.contains("Janky frame")),
        "missing FrameTimeline jank finding: {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.contains("Binder IPC flood") || t.contains("Main-thread sync Binder")),
        "missing Binder IPC finding: {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.contains("mem.rss.anon")),
        "missing RSS leak slope finding: {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.contains("Fatal") || t.contains("FATAL")),
        "missing FATAL EXCEPTION finding: {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.contains("OutOfMemoryError")),
        "missing OutOfMemoryError finding: {titles:?}"
    );

    // 6. Verify all 8 clipboard & file-descriptor export formats.
    let formats = [
        ExportFormat::AiPrompt,
        ExportFormat::MarkdownReport,
        ExportFormat::HtmlReport,
        ExportFormat::JsonBundle,
        ExportFormat::Csv,
        ExportFormat::TrimmedContextPack,
        ExportFormat::AllAppsBugsTxt,
        ExportFormat::SelectedAppBugsTxt,
    ];
    for fmt in formats {
        let opts = ExportOptions {
            format: fmt,
            dataset: "bugs".into(),
            sql: None,
            pivot_config: None,
            ai_diagnosis: Some("Move SQLite query off main thread and cap bitmap LRU.".into()),
            target_upid: None,
            include_system: false,
            trace_name: Some("test.perfetto-trace".into()),
            focus_ts_start_ns: Some(BASE_TS_NS),
            focus_ts_end_ns: Some(BASE_TS_NS + 600_000_000),
            as_markdown: false,
        };
        let payload = generate_copy_payload(&db.conn, Some(&summary), &report, &opts)?;
        assert!(!payload.trim().is_empty(), "export payload for {:?} must not be empty", opts.format);
        if matches!(opts.format, ExportFormat::JsonBundle) {
            let parsed: serde_json::Value = serde_json::from_str(&payload)?;
            assert!(parsed.is_object(), "JsonBundle must be valid JSON object");
        }
    }

    let out_file_path = work.path().join("report.md");
    let mut out_file = File::create(&out_file_path)?;
    out_file.flush()?;
    let raw_fd = out_file.into_raw_fd();
    let export_res = export_to_fd(
        &db.conn,
        Some(&summary),
        &report,
        &ExportOptions {
            format: ExportFormat::MarkdownReport,
            dataset: "bugs".into(),
            sql: None,
            pivot_config: None,
            ai_diagnosis: None,
            target_upid: None,
            include_system: false,
            trace_name: Some("test.perfetto-trace".into()),
            focus_ts_start_ns: None,
            focus_ts_end_ns: None,
            as_markdown: true,
        },
        raw_fd,
    )?;
    assert!(export_res.ok && export_res.bytes_written > 0);
    assert!(fs::metadata(&out_file_path)?.len() == export_res.bytes_written);

    // 7. Verify Android onTrimMemory cache shrink runs cleanly without invalidating DB.
    db.shrink_memory();
    let post_trim = run_sql(&db.conn, "SELECT COUNT(*) FROM slice;", 1)?;
    assert_eq!(post_trim.row_count, 1);

    Ok(())
}
