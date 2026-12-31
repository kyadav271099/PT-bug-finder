//! Panic-safe JNI bridge matching exact FQCN:
//! `com.perfetto.ptbugfinder.nativebridge.NativeRustBridge`
//!
//! Manages a multi-trace handle registry (`i64 -> Arc<TraceHandle>`), background
//! trace loading threads, RAII `JavaVM` callback attachment for Tokio SSE streams,
//! and strict `std::panic::catch_unwind` + local-frame cleanup on every entry point.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};

use ahash::AHashMap;
use jni::objects::{GlobalRef, JByteBuffer, JClass, JLongArray, JObject, JString, JValue};
use jni::sys::{jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};
use rusqlite::params;
use serde::Deserialize;

use crate::ai::{cancel_job, fetch_models_blocking, spawn_ai_analysis, AiAnalysisRequest, StreamSink};
use crate::analyzer::bug_finder::analyze_trace;
use crate::db::{
    list_processes_rich, open_export_readonly_at, open_readonly_at, remove_db_files, TraceDatabase,
};
use crate::export::{
    export_to_fd, export_to_path, generate_copy_payload, truncate_for_clipboard, ExportFormat,
    ExportOptions, ExportResult, CLIPBOARD_MAX_BYTES,
};
use crate::flamegraph::build_flamegraph;
use crate::models::{
    init_rayon_pool, purge_allocator_pages, AnalysisReport, FlamegraphRequest, ParseProgress,
    PivotRequest, RuntimeMemoryBudget, TraceSummary,
};
use crate::parser::{ingest_from_fd_named, ingest_from_path_named};
use crate::query::{compute_pivot, list_presets, run_sql};
use crate::viewport_bridge::{
    clear_track_order_cache, export_viewport_culled, ViewportFilter, VIEWPORT_MODE_FLAMEGRAPH,
    VIEWPORT_MODE_TIMELINE,
};

const BUG_SCAN_IDLE: u8 = 0;
const BUG_SCAN_RUNNING: u8 = 1;
const BUG_SCAN_DONE: u8 = 2;
const BUG_SCAN_ERROR: u8 = 3;

static LOGGER_INIT: Once = Once::new();
static CACHE_DIR: OnceLock<Mutex<PathBuf>> = OnceLock::new();
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);
static HANDLES: OnceLock<Mutex<AHashMap<i64, Arc<TraceHandle>>>> = OnceLock::new();

struct TraceHandle {
    display_name: String,
    db_path: PathBuf,
    budget: RuntimeMemoryBudget,
    progress: Arc<ParseProgress>,
    bug_scan_state: AtomicU8,
    meta: Mutex<TraceMeta>,
    /// Cached per-`upid` bug scan results (`0` = global all-apps scan, `> 0` = targeted single-app scan).
    cached_scans: Mutex<AHashMap<i64, AnalysisReport>>,
}

impl Drop for TraceHandle {
    fn drop(&mut self) {
        if let Ok(mut m) = self.meta.lock() {
            m.db.take();
            m.last_report = None;
            m.bug_counts.clear();
        }
        if let Ok(mut cache) = self.cached_scans.lock() {
            cache.clear();
        }
        remove_db_files(&self.db_path);
        if let Some(parent) = self.db_path.parent() {
            if parent
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.starts_with("trace_"))
                .unwrap_or(false)
            {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
        purge_allocator_pages();
    }
}

struct TraceMeta {
    db: Option<TraceDatabase>,
    summary: Option<TraceSummary>,
    last_report: Option<AnalysisReport>,
    bug_counts: AHashMap<i64, usize>,
    format_label: Option<String>,
    load_error: Option<String>,
}

fn init_logger() {
    LOGGER_INIT.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("PTBugFinderRust"),
        );
    });
    init_rayon_pool();
}

fn cache_dir_store() -> &'static Mutex<PathBuf> {
    CACHE_DIR.get_or_init(|| Mutex::new(PathBuf::from("/data/local/tmp/ptbugfinder")))
}

/// Points SQLite's temp file sorter to `<base_cache>/sqlite_tmp` so `PRAGMA temp_store = FILE`
/// actually spills to writable app-private disk on Android instead of Scudo anon heap.
fn configure_sqlite_tmpdir(base_cache: &std::path::Path) -> PathBuf {
    let tmp_dir = base_cache.join("sqlite_tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);
    // Called during nativeInit before opening any SQLite connections or worker threads.
    #[allow(unused_unsafe)]
    unsafe {
        std::env::set_var("SQLITE_TMPDIR", &tmp_dir);
        std::env::set_var("TMPDIR", &tmp_dir);
    }
    tmp_dir
}

/// Removes any stale SQLite sorter temp files left inside `<base_cache>/sqlite_tmp`.
fn cleanup_sqlite_tmpdir(base_cache: &std::path::Path) {
    let tmp_dir = base_cache.join("sqlite_tmp");
    if let Ok(entries) = std::fs::read_dir(&tmp_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

fn handle_map() -> &'static Mutex<AHashMap<i64, Arc<TraceHandle>>> {
    HANDLES.get_or_init(|| Mutex::new(AHashMap::new()))
}

fn get_handle(id: i64) -> Result<Arc<TraceHandle>, String> {
    let guard = handle_map()
        .lock()
        .map_err(|_| "Handle registry lock poisoned".to_string())?;
    guard
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("Trace handle {id} not found"))
}

fn get_str(env: &mut JNIEnv, s: &JString) -> Result<String, String> {
    if s.is_null() {
        return Err("Null JNI string argument".into());
    }
    env.get_string(s)
        .map(|js| js.into())
        .map_err(|e| format!("Invalid UTF-8 JNI string: {e}"))
}

fn to_jstring(env: &mut JNIEnv, res: Result<String, String>) -> jstring {
    let payload = match res {
        Ok(s) => s,
        Err(msg) => serde_json::json!({ "error": msg }).to_string(),
    };
    match env.new_string(payload) {
        Ok(js) => js.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn compute_bug_counts(
    db_path: &std::path::Path,
    budget: RuntimeMemoryBudget,
    report: &AnalysisReport,
) -> AHashMap<i64, usize> {
    let mut counts: AHashMap<i64, usize> = AHashMap::new();
    if report.findings.is_empty() {
        return counts;
    }
    let Ok(conn) = open_readonly_at(db_path, budget, 0, 0) else {
        return counts;
    };
    let mut tid_to_upid: AHashMap<i32, i64> = AHashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT tid, upid FROM thread") {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(tid), Ok(upid)) = (r.get::<_, i32>(0), r.get::<_, i64>(1)) {
                    tid_to_upid.insert(tid, upid);
                }
            }
        };
    }
    let mut pid_to_upid: AHashMap<i32, i64> = AHashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT pid, upid FROM process") {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(pid), Ok(upid)) = (r.get::<_, i32>(0), r.get::<_, i64>(1)) {
                    pid_to_upid.insert(pid, upid);
                }
            }
        };
    }
    for f in &report.findings {
        if let Some(u) = f.upid.filter(|&u| u > 0) {
            *counts.entry(u).or_insert(0) += 1;
            continue;
        }
        if f.tid <= 0 {
            continue;
        }
        let upid_opt = tid_to_upid
            .get(&f.tid)
            .or_else(|| pid_to_upid.get(&f.tid))
            .copied();
        if let Some(upid) = upid_opt {
            *counts.entry(upid).or_insert(0) += 1;
        }
    }
    counts
}

fn ensure_report(
    handle: &TraceHandle,
    target_upid: Option<i64>,
    t0: Option<i64>,
    t1: Option<i64>,
) -> Result<AnalysisReport, String> {
    let is_unbounded = t0.is_none() && t1.is_none();
    let cache_key = target_upid.filter(|&u| u > 0).unwrap_or(0);
    if is_unbounded {
        if let Ok(cache) = handle.cached_scans.lock() {
            if let Some(hit) = cache.get(&cache_key) {
                return Ok(hit.clone());
            }
            if cache_key > 0
                && handle.bug_scan_state.load(Ordering::Acquire) == BUG_SCAN_DONE
            {
                if let Some(global) = cache.get(&0) {
                    let isolated = filter_report_to_upid(global.clone(), cache_key);
                    drop(cache);
                    if let Ok(mut cache_w) = handle.cached_scans.lock() {
                        cache_w.insert(cache_key, isolated.clone());
                    }
                    return Ok(isolated);
                }
            }
        }
    }

    let (start_ts, end_ts) = {
        let m = handle
            .meta
            .lock()
            .map_err(|_| "Handle metadata lock poisoned".to_string())?;
        let s = m.summary.as_ref();
        (
            s.map(|x| x.start_ts_ns).unwrap_or(0),
            s.map(|x| x.end_ts_ns).unwrap_or(0),
        )
    };
    let report = analyze_trace(
        &handle.db_path,
        handle.budget,
        start_ts,
        end_ts,
        target_upid,
        t0,
        t1,
    )
    .map_err(|e| e.to_string())?;
    if is_unbounded {
        if let Ok(mut cache) = handle.cached_scans.lock() {
            cache.insert(cache_key, report.clone());
        }
        if cache_key == 0 {
            let counts = compute_bug_counts(&handle.db_path, handle.budget, &report);
            if let Ok(mut m) = handle.meta.lock() {
                m.last_report = Some(report.clone());
                m.bug_counts = counts;
            }
            handle
                .bug_scan_state
                .store(BUG_SCAN_DONE, Ordering::Release);
        }
    }
    Ok(report)
}

fn spawn_load_job(display_name: String, source: LoadSource) -> Result<i64, String> {
    init_logger();
    let handle_id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    let base_cache = cache_dir_store()
        .lock()
        .map_err(|_| "Cache dir lock poisoned".to_string())?
        .clone();
    let trace_dir = base_cache.join(format!("trace_{handle_id}"));
    let budget = RuntimeMemoryBudget::detect();
    let progress = Arc::new(ParseProgress::new(0));
    progress
        .stage
        .store(ParseProgress::STAGE_DETECT, Ordering::Release);

    let db_path = trace_dir.join("pt_active_trace.db");
    let handle = Arc::new(TraceHandle {
        display_name: display_name.clone(),
        db_path,
        budget,
        progress: progress.clone(),
        bug_scan_state: AtomicU8::new(BUG_SCAN_IDLE),
        meta: Mutex::new(TraceMeta {
            db: None,
            summary: None,
            last_report: None,
            bug_counts: AHashMap::new(),
            format_label: None,
            load_error: None,
        }),
        cached_scans: Mutex::new(AHashMap::new()),
    });

    if let Ok(mut map) = handle_map().lock() {
        map.insert(handle_id, handle.clone());
    }

    let source_kind = match &source {
        LoadSource::Fd(fd) => format!("fd={fd}"),
        LoadSource::Path(p) => format!("path={}", p.display()),
    };
    log::info!("spawn_load_job[{handle_id}]: start '{display_name}' ({source_kind})");

    let spawn_res = std::thread::Builder::new()
        .name(String::from("ptbf-parse"))
        .spawn(move || {
            let mut db = match TraceDatabase::create_or_reset(&trace_dir, budget) {
                Ok(d) => d,
                Err(e) => {
                    let msg = e.to_string();
                    log::error!(
                        "spawn_load_job[{handle_id}]: failed to create DB for '{display_name}': {msg}"
                    );
                    if let Ok(mut m) = handle.meta.lock() {
                        m.load_error = Some(msg);
                    }
                    progress
                        .stage
                        .store(ParseProgress::STAGE_ERROR, Ordering::Release);
                    return;
                }
            };

            let res = match source {
                LoadSource::Fd(fd) => {
                    ingest_from_fd_named(fd, &display_name, &mut db, budget, &progress)
                }
                LoadSource::Path(p) => {
                    ingest_from_path_named(&p, &display_name, &mut db, budget, &progress)
                }
            };

            match res {
                Ok(outcome) => {
                    let s = outcome.summary.clone();
                    let db_path = db.db_path.clone();
                    let start_ts = db.start_ts_ns;
                    let end_ts = db.end_ts_ns;
                    let dur_s = (s.end_ts_ns.saturating_sub(s.start_ts_ns)).max(0) as f64
                        / 1_000_000_000.0;
                    log::info!(
                        "Loaded trace[{handle_id}] '{}' ok in {} ms: format={} mode={} st_size={}B read={}B packets={} comp_inflated={} tracks={} slices={} sched={} counters={} frames={} logs={} bounds={}..{} (dur={dur_s:.2}s) (async bug scan starting)",
                        display_name,
                        outcome.elapsed_ms,
                        outcome.format_label,
                        outcome.ingestion_mode,
                        outcome.st_size_bytes,
                        outcome.bytes_read,
                        outcome.packets_decoded,
                        outcome.compressed_packets_inflated,
                        s.track_count,
                        s.slice_count,
                        s.sched_count,
                        s.counter_count,
                        s.frame_count,
                        s.log_count,
                        s.start_ts_ns,
                        s.end_ts_ns
                    );
                    if let Ok(mut m) = handle.meta.lock() {
                        m.format_label = Some(outcome.format_label);
                        m.summary = Some(outcome.summary);
                        m.db = Some(db);
                    }
                    // Progressive instant READY: timeline renders immediately while bugs scan in background.
                    handle
                        .bug_scan_state
                        .store(BUG_SCAN_RUNNING, Ordering::Release);
                    progress
                        .stage
                        .store(ParseProgress::STAGE_DONE, Ordering::Release);

                    let scan_handle = handle.clone();
                    let scan_name = display_name.clone();
                    let scan_spawn = std::thread::Builder::new()
                        .name(String::from("ptbf-scan"))
                        .spawn(move || {
                            if scan_handle.progress.is_cancelled() {
                                scan_handle
                                    .bug_scan_state
                                    .store(BUG_SCAN_IDLE, Ordering::Release);
                                return;
                            }
                            let scan_started = std::time::Instant::now();
                            match analyze_trace(
                                &db_path, budget, start_ts, end_ts, None, None, None,
                            ) {
                                Ok(report) => {
                                    let total = report.total_findings;
                                    let score = report.health_score;
                                    let counts = compute_bug_counts(&db_path, budget, &report);
                                    if let Ok(mut cache) = scan_handle.cached_scans.lock() {
                                        cache.insert(0, report.clone());
                                    }
                                    if let Ok(mut m) = scan_handle.meta.lock() {
                                        m.last_report = Some(report);
                                        m.bug_counts = counts;
                                    }
                                    scan_handle
                                        .bug_scan_state
                                        .store(BUG_SCAN_DONE, Ordering::Release);
                                    let elapsed_ms = scan_started.elapsed().as_millis();
                                    log::info!(
                                        "Async bug scan[{handle_id}] '{}' done: findings={total} health={score} ms={elapsed_ms}",
                                        scan_name
                                    );
                                }
                                Err(e) => {
                                    let elapsed_ms = scan_started.elapsed().as_millis();
                                    scan_handle
                                        .bug_scan_state
                                        .store(BUG_SCAN_ERROR, Ordering::Release);
                                    log::error!(
                                        "Async bug scan[{handle_id}] '{}' failed (ms={elapsed_ms}): {e}",
                                        scan_name
                                    );
                                }
                            }
                        });
                    if let Err(e) = scan_spawn {
                        handle
                            .bug_scan_state
                            .store(BUG_SCAN_ERROR, Ordering::Release);
                        log::error!("Failed to spawn async bug scanner[{handle_id}]: {e}");
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    log::error!(
                        "Failed to load trace[{handle_id}] '{display_name}': {msg}"
                    );
                    if let Ok(mut m) = handle.meta.lock() {
                        m.load_error = Some(msg);
                    }
                    progress
                        .stage
                        .store(ParseProgress::STAGE_ERROR, Ordering::Release);
                }
            }
        });

    if let Err(e) = spawn_res {
        if let Ok(mut map) = handle_map().lock() {
            map.remove(&handle_id);
        }
        log::error!("Failed to spawn loader thread for handle {handle_id}: {e}");
        return Err(format!("Failed to spawn loader thread: {e}"));
    }

    Ok(handle_id)
}

enum LoadSource {
    Fd(i32),
    Path(PathBuf),
}

/// RAII wrapper ensuring a JNI `GlobalRef` is always deleted on an attached thread,
/// eliminating ART "detached thread drop" warnings on Tokio worker teardown.
struct SafeGlobalRef {
    vm: Arc<JavaVM>,
    inner: Option<GlobalRef>,
}

impl SafeGlobalRef {
    fn new(vm: Arc<JavaVM>, inner: GlobalRef) -> Self {
        Self {
            vm,
            inner: Some(inner),
        }
    }

    fn as_obj(&self) -> Option<&JObject<'_>> {
        self.inner.as_ref().map(|g| g.as_obj())
    }
}

impl Drop for SafeGlobalRef {
    fn drop(&mut self) {
        let Some(g) = self.inner.take() else {
            return;
        };
        match self.vm.attach_current_thread() {
            Ok(_guard) => drop(g),
            Err(_) => {
                // VM is shutting down or refuses attach; leak rather than trigger UB.
                std::mem::forget(g);
            }
        }
    }
}

struct JniStreamSink {
    vm: Arc<JavaVM>,
    callback: SafeGlobalRef,
}

impl JniStreamSink {
    fn invoke_str(&self, method: &str, arg: &str) {
        let Some(cb_obj) = self.callback.as_obj() else {
            return;
        };
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let js = env.new_string(arg)?;
            let _ = env.call_method(
                cb_obj,
                method,
                "(Ljava/lang/String;)V",
                &[JValue::Object(&js)],
            );
            Ok(())
        });
    }
}

impl StreamSink for JniStreamSink {
    fn on_chunk(&self, delta: &str) {
        self.invoke_str("onChunk", delta);
    }

    fn on_complete(&self, full_response: &str) {
        self.invoke_str("onComplete", full_response);
    }

    fn on_error(&self, code: &str, message: &str) {
        let Some(cb_obj) = self.callback.as_obj() else {
            return;
        };
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let _ = env.with_local_frame(8, |env| -> jni::errors::Result<()> {
            let jc = env.new_string(code)?;
            let jm = env.new_string(message)?;
            let _ = env.call_method(
                cb_obj,
                "onError",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&jc), JValue::Object(&jm)],
            );
            Ok(())
        });
    }
}

#[derive(Deserialize)]
struct ViewportRequest {
    ts_start_ns: i64,
    ts_end_ns: i64,
    #[serde(default = "default_max_slices")]
    max_slices: usize,
    #[serde(default)]
    include_flamegraph: bool,
    #[serde(default, alias = "renderMode", alias = "render_mode")]
    mode: Option<u8>,
    #[serde(default, alias = "targetUpid")]
    target_upid: Option<i64>,
    #[serde(default, alias = "scrollY")]
    scroll_y: f32,
    #[serde(default, alias = "viewportHeightPx")]
    viewport_height_px: f32,
    #[serde(default, alias = "trackHeightPx")]
    track_height_px: f32,
}

fn default_max_slices() -> usize {
    15_000
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    cache_dir: JString,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        init_logger();
        let mut sqlite_tmp = PathBuf::new();
        if let Ok(dir) = get_str(&mut env, &cache_dir) {
            let base = PathBuf::from(dir);
            sqlite_tmp = configure_sqlite_tmpdir(&base);
            cleanup_sqlite_tmpdir(&base);
            if let Ok(mut guard) = cache_dir_store().lock() {
                *guard = base;
            }
        }
        let budget = RuntimeMemoryBudget::detect();
        log::info!(
            "PT bug finder Rust engine initialized: page={}B ram={}B sqlite_tmp={}",
            budget.page_size,
            budget.total_ram_bytes,
            sqlite_tmp.display()
        );
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeOnTrimMemory(
    _env: JNIEnv,
    _class: JClass,
    level: jint,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let started = std::time::Instant::now();
        init_logger();
        let tier = if level >= 40 {
            "background"
        } else {
            "ui_hidden_light"
        };
        if level >= 40 {
            clear_track_order_cache();
        }
        // Strictly non-blocking: NEVER call Mutex::lock() on Android's main thread.
        let Ok(map) = handle_map().try_lock() else {
            log::info!(
                "onTrimMemory({level}, tier={tier}): skipped_busy=registry_locked ms={}",
                started.elapsed().as_millis()
            );
            return;
        };
        let total = map.len();
        let mut db_count = 0usize;
        let mut skipped_busy = 0usize;
        for handle in map.values() {
            // Never drop active session metadata or track caches on TRIM_MEMORY_UI_HIDDEN (20).
            let Ok(m) = handle.meta.try_lock() else {
                skipped_busy += 1;
                continue;
            };
            if let Some(ref db) = m.db {
                if level >= 40 {
                    db.trim_background_caches();
                } else {
                    db.shrink_memory();
                }
                db_count += 1;
            }
        }
        log::info!(
            "onTrimMemory({level}, tier={tier}): trimmed={db_count} skipped_busy={skipped_busy} total={total} ms={}",
            started.elapsed().as_millis()
        );
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeOpenTraceFd(
    mut env: JNIEnv,
    _class: JClass,
    fd: jint,
    display_name: JString,
) -> jlong {
    catch_unwind(AssertUnwindSafe(|| {
        init_logger();
        if fd < 0 {
            log::error!("nativeOpenTraceFd rejected negative fd={fd}");
            return -1;
        }
        let name = get_str(&mut env, &display_name).unwrap_or_else(|_| "trace.perfetto-trace".into());
        spawn_load_job(name, LoadSource::Fd(fd)).unwrap_or(-2)
    }))
    .unwrap_or(-99)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeOpenTracePath(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
    display_name: JString,
) -> jlong {
    catch_unwind(AssertUnwindSafe(|| {
        init_logger();
        let Ok(p) = get_str(&mut env, &path) else {
            log::error!("nativeOpenTracePath rejected invalid path");
            return -1;
        };
        let name = get_str(&mut env, &display_name).unwrap_or_else(|_| p.clone());
        spawn_load_job(name, LoadSource::Path(PathBuf::from(p))).unwrap_or(-2)
    }))
    .unwrap_or(-99)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeGetLoadProgress(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let snap = handle.progress.snapshot();
        let (err, fmt_label, summary_opt) = match handle.meta.lock() {
            Ok(m) => (m.load_error.clone(), m.format_label.clone(), m.summary.clone()),
            Err(_) => (None, None, None),
        };
        let state = match snap.stage {
            ParseProgress::STAGE_DONE => "READY",
            ParseProgress::STAGE_ERROR => "ERROR",
            _ => "LOADING",
        };
        let stage_name = match snap.stage {
            ParseProgress::STAGE_DETECT => "detect",
            ParseProgress::STAGE_DECOMPRESS => "decompress",
            ParseProgress::STAGE_INGEST => "ingest",
            ParseProgress::STAGE_INDEX => "index",
            ParseProgress::STAGE_ANALYZE => "analyze",
            ParseProgress::STAGE_DONE => "ready",
            ParseProgress::STAGE_ERROR => "error",
            _ => "idle",
        };
        let percent: u8 = if snap.stage == ParseProgress::STAGE_DONE {
            100
        } else if snap.stage == ParseProgress::STAGE_ERROR {
            0
        } else if snap.total_bytes > 0 {
            ((snap.bytes_read.saturating_mul(100)) / snap.total_bytes).min(99) as u8
        } else {
            match snap.stage {
                ParseProgress::STAGE_DETECT => 5,
                ParseProgress::STAGE_DECOMPRESS => 20,
                ParseProgress::STAGE_INGEST => 50,
                ParseProgress::STAGE_INDEX => 80,
                ParseProgress::STAGE_ANALYZE => 92,
                _ => 0,
            }
        };
        let slices = summary_opt
            .as_ref()
            .map(|s| s.slice_count.max(0) as u64)
            .unwrap_or(snap.slices_ingested);
        let sched = summary_opt
            .as_ref()
            .map(|s| s.sched_count.max(0) as u64)
            .unwrap_or(snap.sched_ingested);
        let tracks = summary_opt
            .as_ref()
            .map(|s| s.track_count.max(0) as u64)
            .unwrap_or(snap.tracks_ingested);
        let min_ns = summary_opt
            .as_ref()
            .map(|s| s.start_ts_ns)
            .unwrap_or(snap.min_ts_ns);
        let max_ns = summary_opt
            .as_ref()
            .map(|s| s.end_ts_ns)
            .unwrap_or(snap.max_ts_ns);

        let scan_state = handle.bug_scan_state.load(Ordering::Acquire);
        serde_json::to_string(&serde_json::json!({
            "handle": handle_id,
            "display_name": handle.display_name,
            "state": state,
            "percent": percent,
            "stage": snap.stage,
            "stage_name": stage_name,
            "bug_scan_state": scan_state,
            "format": fmt_label.unwrap_or_default(),
            "packets": snap.packets_parsed,
            "compressed_packets": snap.compressed_packets,
            "slices": slices,
            "sched": sched,
            "tracks": tracks,
            "minNs": min_ns,
            "maxNs": max_ns,
            "total_bytes": snap.total_bytes,
            "bytes_read": snap.bytes_read,
            "packets_parsed": snap.packets_parsed,
            "slices_ingested": slices,
            "rss_bytes": snap.rss_bytes,
            "cancelled": snap.cancelled,
            "error": err,
        }))
        .map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeGetLoadProgress".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeGetBugScanStatus(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let code = handle.bug_scan_state.load(Ordering::Acquire);
        let state = match code {
            BUG_SCAN_RUNNING => "RUNNING",
            BUG_SCAN_DONE => "DONE",
            BUG_SCAN_ERROR => "ERROR",
            _ => "IDLE",
        };
        let report_opt = handle
            .meta
            .lock()
            .ok()
            .and_then(|m| m.last_report.clone());
        serde_json::to_string(&serde_json::json!({
            "handle": handle_id,
            "bug_scan_state": code,
            "state": state,
            "total_findings": report_opt.as_ref().map(|r| r.total_findings).unwrap_or(0),
            "health_score": report_opt.as_ref().map(|r| r.health_score).unwrap_or(100),
            "critical_count": report_opt.as_ref().map(|r| r.critical_count).unwrap_or(0),
            "high_count": report_opt.as_ref().map(|r| r.high_count).unwrap_or(0),
            "medium_count": report_opt.as_ref().map(|r| r.medium_count).unwrap_or(0),
            "low_count": report_opt.as_ref().map(|r| r.low_count).unwrap_or(0),
        }))
        .map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeGetBugScanStatus".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeCloseTrace(
    _env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        clear_track_order_cache();
        let removed = handle_map()
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&handle_id));
        if let Some(handle) = removed {
            handle.progress.cancel();
            if let Ok(mut m) = handle.meta.lock() {
                m.db.take();
                m.last_report = None;
                m.bug_counts.clear();
            }
            if let Ok(mut cache) = handle.cached_scans.lock() {
                cache.clear();
            }
            remove_db_files(&handle.db_path);
            if let Some(parent) = handle.db_path.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
            drop(handle);
        }
        let base_cache = cache_dir_store().lock().ok().map(|g| g.clone());
        if let Some(dir) = base_cache {
            cleanup_sqlite_tmpdir(&dir);
        }
        purge_allocator_pages();
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeGetTraceOverview(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let (summary, report, bug_counts) = {
            let m = handle
                .meta
                .lock()
                .map_err(|_| "Meta lock poisoned".to_string())?;
            (m.summary.clone(), m.last_report.clone(), m.bug_counts.clone())
        };
        let conn = open_readonly_at(
            &handle.db_path,
            handle.budget,
            summary.as_ref().map(|s| s.start_ts_ns).unwrap_or(0),
            summary.as_ref().map(|s| s.end_ts_ns).unwrap_or(0),
        )
        .map_err(|e| e.to_string())?;
        let procs = list_processes_rich(&conn, &bug_counts).unwrap_or_default();
        let presets: Vec<serde_json::Value> = list_presets()
            .into_iter()
            .map(|(id, label)| serde_json::json!({ "id": id, "label": label }))
            .collect();
        serde_json::to_string(&serde_json::json!({
            "display_name": handle.display_name,
            "summary": summary,
            "health_score": report.as_ref().map(|r| r.health_score).unwrap_or(100),
            "bug_scan_state": handle.bug_scan_state.load(Ordering::Acquire),
            "processes": procs,
            "presets": presets,
        }))
        .map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeGetTraceOverview".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeRunBugScan(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    target_upid: jlong,
    start_ns: jlong,
    end_ns: jlong,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let upid_opt = if target_upid > 0 {
            Some(target_upid)
        } else {
            None
        };
        let (t0, t1) = if end_ns > start_ns && start_ns >= 0 {
            (Some(start_ns), Some(end_ns))
        } else {
            (None, None)
        };
        let report = ensure_report(&handle, upid_opt, t0, t1)?;
        serde_json::to_string(&report).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeRunBugScan".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeExecuteSql(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    sql: JString,
    max_rows: jint,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let query = get_str(&mut env, &sql)?;
        let (s0, s1) = handle
            .meta
            .lock()
            .ok()
            .and_then(|m| m.summary.as_ref().map(|s| (s.start_ts_ns, s.end_ts_ns)))
            .unwrap_or((0, 0));
        let conn = open_readonly_at(&handle.db_path, handle.budget, s0, s1)
            .map_err(|e| e.to_string())?;
        let res = run_sql(&conn, &query, max_rows.max(1) as usize).map_err(|e| e.to_string())?;
        serde_json::to_string(&res).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeExecuteSql".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeRunPivot(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    config_json: JString,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let raw = get_str(&mut env, &config_json)?;
        let req: PivotRequest = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let (s0, s1) = handle
            .meta
            .lock()
            .ok()
            .and_then(|m| m.summary.as_ref().map(|s| (s.start_ts_ns, s.end_ts_ns)))
            .unwrap_or((0, 0));
        let conn = open_readonly_at(&handle.db_path, handle.budget, s0, s1)
            .map_err(|e| e.to_string())?;
        let rows = compute_pivot(&conn, &req).map_err(|e| e.to_string())?;
        serde_json::to_string(&rows).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeRunPivot".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeBuildFlamegraph(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    config_json: JString,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let raw = get_str(&mut env, &config_json)?;
        let req: FlamegraphRequest = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let (s0, s1) = handle
            .meta
            .lock()
            .ok()
            .and_then(|m| m.summary.as_ref().map(|s| (s.start_ts_ns, s.end_ts_ns)))
            .unwrap_or((0, 0));
        let conn = open_readonly_at(&handle.db_path, handle.budget, s0, s1)
            .map_err(|e| e.to_string())?;
        let fg = build_flamegraph(&conn, &req).map_err(|e| e.to_string())?;
        serde_json::to_string(&fg).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeBuildFlamegraph".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeGetSliceDetails(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    slice_id: jlong,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let conn =
            open_readonly_at(&handle.db_path, handle.budget, 0, 0).map_err(|e| e.to_string())?;
        let (name, cat, ts, dur, self_dur, depth, asid, tname, tid, pname): (
            String,
            String,
            i64,
            i64,
            i64,
            i32,
            Option<i64>,
            String,
            i32,
            String,
        ) = conn
            .query_row(
                "SELECT s.name, s.category, s.ts, s.dur, s.self_dur, s.depth, s.arg_set_id,
                        COALESCE(t.name, ''), COALESCE(t.tid, 0), COALESCE(p.name, '')
                 FROM slice s
                 LEFT JOIN thread t ON t.utid = s.utid
                 LEFT JOIN process p ON p.upid = s.upid
                 WHERE s.id = ?1",
                params![slice_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;

        let mut args = Vec::new();
        if let Some(a) = asid {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT key, COALESCE(string_value, CAST(int_value AS TEXT), CAST(real_value AS TEXT), '')
                 FROM args WHERE arg_set_id = ?1 LIMIT 64",
            ) {
                if let Ok(mut rows) = stmt.query(params![a]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(k), Ok(v)) = (r.get::<_, String>(0), r.get::<_, String>(1)) {
                            args.push(serde_json::json!({ "key": k, "value": v }));
                        }
                    }
                };
            }
        }

        serde_json::to_string(&serde_json::json!({
            "id": slice_id,
            "name": name,
            "category": cat,
            "ts_ns": ts,
            "dur_ns": dur,
            "dur_ms": dur as f64 / 1_000_000.0,
            "self_dur_ms": self_dur as f64 / 1_000_000.0,
            "depth": depth,
            "thread_name": tname,
            "tid": tid,
            "process_name": pname,
            "args": args,
        }))
        .map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeGetSliceDetails".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeGetAreaSelectionSummary(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    start_ns: jlong,
    end_ns: jlong,
    track_ids: JLongArray,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let mut ids: Vec<i64> = Vec::new();
        if !track_ids.is_null() {
            if let Ok(len) = env.get_array_length(&track_ids) {
                if len > 0 && len < 4000 {
                    ids.resize(len as usize, 0);
                    let _ = env.get_long_array_region(&track_ids, 0, &mut ids);
                }
            }
        }
        let conn =
            open_readonly_at(&handle.db_path, handle.budget, 0, 0).map_err(|e| e.to_string())?;
        let pivot = compute_pivot(
            &conn,
            &PivotRequest {
                group_by: "slice".into(),
                ts_start: Some(start_ns),
                ts_end: Some(end_ns),
                upid: None,
                track_ids: ids,
                sort_by: "sum".into(),
                limit: 50,
            },
        )
        .map_err(|e| e.to_string())?;
        serde_json::to_string(&serde_json::json!({
            "start_ns": start_ns,
            "end_ns": end_ns,
            "span_ms": (end_ns - start_ns).max(0) as f64 / 1_000_000.0,
            "top_slices": pivot,
        }))
        .map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeGetAreaSelectionSummary".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeSearchTrace(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    query: JString,
    limit: jint,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let handle = get_handle(handle_id)?;
        let q = get_str(&mut env, &query)?;
        let pattern = format!("%{}%", q.trim());
        let cap = limit.clamp(1, 500) as i64;
        let conn =
            open_readonly_at(&handle.db_path, handle.budget, 0, 0).map_err(|e| e.to_string())?;
        let mut hits = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, '')
                     FROM slice s
                     LEFT JOIN thread t ON t.utid = s.utid
                     WHERE s.name LIKE ?1
                     ORDER BY s.dur DESC LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let mut rows = stmt
                .query(params![pattern, cap])
                .map_err(|e| e.to_string())?;
            while let Ok(Some(r)) = rows.next() {
                hits.push(serde_json::json!({
                    "kind": "slice",
                    "id": r.get::<_, i64>(0).unwrap_or(0),
                    "ts_ns": r.get::<_, i64>(1).unwrap_or(0),
                    "dur_ms": r.get::<_, i64>(2).unwrap_or(0) as f64 / 1_000_000.0,
                    "label": r.get::<_, String>(3).unwrap_or_default(),
                    "detail": r.get::<_, String>(4).unwrap_or_default(),
                }));
            }
        }
        {
            let mut stmt = conn
                .prepare(
                    "SELECT id, ts, tag, msg FROM android_logs
                     WHERE msg LIKE ?1 OR tag LIKE ?1
                     ORDER BY ts ASC LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let mut rows = stmt
                .query(params![pattern, cap / 2 + 10])
                .map_err(|e| e.to_string())?;
            while let Ok(Some(r)) = rows.next() {
                hits.push(serde_json::json!({
                    "kind": "log",
                    "id": r.get::<_, i64>(0).unwrap_or(0),
                    "ts_ns": r.get::<_, i64>(1).unwrap_or(0),
                    "dur_ms": 0.0,
                    "label": r.get::<_, String>(2).unwrap_or_default(),
                    "detail": r.get::<_, String>(3).unwrap_or_default(),
                }));
            }
        }
        serde_json::to_string(&hits).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeSearchTrace".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativePopulateViewportBuffer(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    viewport_json: JString,
    out_buffer: JByteBuffer,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| -> i32 {
        let Ok(handle) = get_handle(handle_id) else {
            return -1;
        };
        let Ok(raw) = get_str(&mut env, &viewport_json) else {
            return -2;
        };
        let Ok(req) = serde_json::from_str::<ViewportRequest>(&raw) else {
            return -3;
        };
        let ptr = match env.get_direct_buffer_address(&out_buffer) {
            Ok(p) if !p.is_null() => p,
            _ => return -4,
        };
        let cap = match env.get_direct_buffer_capacity(&out_buffer) {
            Ok(c) => c,
            Err(_) => return -4,
        };
        // SAFETY: Valid caller-owned DirectByteBuffer slice for the duration of this JNI call.
        let dst = unsafe { std::slice::from_raw_parts_mut(ptr, cap) };
        let Ok(conn) = open_readonly_at(&handle.db_path, handle.budget, 0, 0) else {
            return -5;
        };
        let effective_mode = req.mode.unwrap_or(if req.include_flamegraph {
            VIEWPORT_MODE_FLAMEGRAPH
        } else {
            VIEWPORT_MODE_TIMELINE
        });
        let target_upid = req.target_upid.filter(|&u| u > 0);
        let fg = if effective_mode == VIEWPORT_MODE_FLAMEGRAPH || req.include_flamegraph {
            build_flamegraph(
                &conn,
                &FlamegraphRequest {
                    source: "slice".into(),
                    upid: target_upid,
                    utid: None,
                    ts_start: Some(req.ts_start_ns),
                    ts_end: Some(req.ts_end_ns),
                    search: None,
                    pivot: None,
                    max_depth: 64,
                },
            )
            .ok()
        } else {
            None
        };
        let filter = ViewportFilter {
            mode: effective_mode,
            target_upid,
            scroll_y: req.scroll_y,
            viewport_height_px: req.viewport_height_px,
            track_height_px: req.track_height_px,
        };
        match export_viewport_culled(
            &conn,
            req.ts_start_ns,
            req.ts_end_ns,
            req.max_slices,
            fg.as_ref(),
            &filter,
            dst,
        ) {
            Ok(n) => n as i32,
            Err(crate::models::EngineError::BufferTooSmall { needed, .. }) => -(needed as i32),
            Err(e) => {
                log::error!("export_viewport_culled failed for handle {handle_id}: {e}");
                -6
            }
        }
    }))
    .unwrap_or(-99)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeFetchProviderModels(
    mut env: JNIEnv,
    _class: JClass,
    provider_json: JString,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let raw = get_str(&mut env, &provider_json)?;
        let resp = fetch_models_blocking(&raw);
        serde_json::to_string(&resp).map_err(|e| e.to_string())
    }))
    .unwrap_or_else(|_| Err("Panic in nativeFetchProviderModels".into()));
    to_jstring(&mut env, out)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeStartAiAnalysis(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    request_json: JString,
    callback: JObject,
) -> jlong {
    catch_unwind(AssertUnwindSafe(|| -> jlong {
        if callback.is_null() {
            return -1;
        }
        let Ok(handle) = get_handle(handle_id) else {
            return -2;
        };
        let Ok(raw) = get_str(&mut env, &request_json) else {
            return -3;
        };
        let Ok(req) = serde_json::from_str::<AiAnalysisRequest>(&raw) else {
            return -4;
        };
        let Ok(vm) = env.get_java_vm() else {
            return -5;
        };
        let Ok(global_cb) = env.new_global_ref(callback) else {
            return -6;
        };

        let (summary, report_opt) = match handle.meta.lock() {
            Ok(m) => (m.summary.clone(), m.last_report.clone()),
            Err(_) => return -7,
        };
        let report = match report_opt {
            Some(r) => r,
            None => match ensure_report(
                &handle,
                req.focus.target_upid,
                req.focus.ts_start_ns,
                req.focus.ts_end_ns,
            ) {
                Ok(r) => r,
                Err(_) => return -8,
            },
        };
        let s0 = summary.as_ref().map(|s| s.start_ts_ns).unwrap_or(0);
        let s1 = summary.as_ref().map(|s| s.end_ts_ns).unwrap_or(0);
        let vm = Arc::new(vm);
        let sink = Arc::new(JniStreamSink {
            vm: vm.clone(),
            callback: SafeGlobalRef::new(vm, global_cb),
        });
        spawn_ai_analysis(
            handle.db_path.clone(),
            handle.budget,
            s0,
            s1,
            summary,
            report,
            req,
            sink,
        )
        .unwrap_or(-9)
    }))
    .unwrap_or(-99)
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeCancelAiAnalysis(
    _env: JNIEnv,
    _class: JClass,
    job_id: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        cancel_job(job_id);
    }));
}

fn export_error_json(format: &str, msg: impl Into<String>) -> String {
    let res = ExportResult {
        ok: false,
        bytes_written: 0,
        finding_count: 0,
        format: format.to_string(),
        error: Some(msg.into()),
    };
    serde_json::to_string(&res).unwrap_or_else(|_| {
        String::from(r#"{"ok":false,"bytesWritten":0,"findingCount":0,"format":"unknown","error":"Export serialization failed"}"#)
    })
}

fn prepare_export_context(
    handle: &TraceHandle,
    raw_opts: &str,
) -> Result<(ExportOptions, Option<TraceSummary>, AnalysisReport, rusqlite::Connection), (String, String)> {
    let mut opts: ExportOptions = serde_json::from_str(raw_opts).map_err(|e| {
        let msg = format!("Invalid export options JSON: {e}");
        log::error!("Export/Copy options parse error: {msg} raw={raw_opts}");
        (String::from("unknown"), msg)
    })?;
    let fmt = opts.format.wire_name().to_string();
    if opts.trace_name.is_none() {
        opts.trace_name = Some(handle.display_name.clone());
    }
    let (summary, report_opt) = {
        let m = handle.meta.lock().map_err(|_| {
            let msg = String::from("Meta lock poisoned");
            log::error!("Export/Copy error: {msg}");
            (fmt.clone(), msg)
        })?;
        (m.summary.clone(), m.last_report.clone())
    };
    let (s0, s1) = summary
        .as_ref()
        .map(|s| (s.start_ts_ns, s.end_ts_ns))
        .unwrap_or((0, 0));
    let report = resolve_export_report(handle, report_opt, &opts).map_err(|e| {
        log::error!("Export/Copy report resolution failed (format={fmt}): {e}");
        (fmt.clone(), e)
    })?;
    let conn = open_export_readonly_at(&handle.db_path, s0, s1).map_err(|e| {
        let msg = format!("Failed to open read-only DB for export: {e}");
        log::error!("Export/Copy DB open failed (format={fmt}, path={}): {msg}", handle.db_path.display());
        (fmt.clone(), msg)
    })?;
    Ok((opts, summary, report, conn))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CopyPayloadResult {
    ok: bool,
    text: String,
    bytes: usize,
    finding_count: usize,
    truncated: bool,
    app_label: String,
    error: Option<String>,
}

fn copy_error_json(msg: impl Into<String>) -> String {
    let res = CopyPayloadResult {
        ok: false,
        text: String::new(),
        bytes: 0,
        finding_count: 0,
        truncated: false,
        app_label: String::new(),
        error: Some(msg.into()),
    };
    serde_json::to_string(&res).unwrap_or_else(|_| {
        String::from(r#"{"ok":false,"text":"","bytes":0,"findingCount":0,"truncated":false,"appLabel":"","error":"Copy serialization failed"}"#)
    })
}

fn resolve_copy_app_label(
    conn: &rusqlite::Connection,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> String {
    let target = opts.target_upid.or(report.target_upid).filter(|&u| u > 0);
    if let Some(upid) = target {
        let from_db = conn.query_row(
            "SELECT COALESCE(NULLIF(package_name, ''), NULLIF(name, ''), '') FROM process WHERE upid = ?1 LIMIT 1",
            rusqlite::params![upid],
            |r| r.get::<_, String>(0),
        );
        if let Ok(lbl) = from_db {
            if !lbl.is_empty() {
                return lbl;
            }
        }
        if let Some(h) = report.app_health_scores.iter().find(|h| h.upid == upid) {
            if !h.package_name.is_empty() {
                return h.package_name.clone();
            }
            if !h.display_name.is_empty() {
                return h.display_name.clone();
            }
        }
        return format!("upid_{upid}");
    }
    if matches!(opts.format, ExportFormat::SelectedAppBugsTxt) {
        if let Ok(lbl) = conn.query_row(
            "SELECT COALESCE(NULLIF(package_name, ''), NULLIF(name, ''), 'top-app')
             FROM process WHERE is_android_app = 1 AND upid > 0 ORDER BY upid ASC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        ) {
            if !lbl.is_empty() {
                return lbl;
            }
        }
    }
    String::from("All Apps")
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeGenerateCopyPayload(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    options_json: JString,
) -> jstring {
    let out = catch_unwind(AssertUnwindSafe(|| -> String {
        let started = std::time::Instant::now();
        init_logger();
        let raw = match get_str(&mut env, &options_json) {
            Ok(s) => s,
            Err(e) => {
                log::info!("Export/Copy entry: fn=nativeGenerateCopyPayload handle={handle_id} opts=<invalid>");
                log::error!("Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} err={e}");
                return copy_error_json(e);
            }
        };
        log::info!(
            "Export/Copy entry: fn=nativeGenerateCopyPayload handle={handle_id} opts={raw}"
        );
        let handle = match get_handle(handle_id) {
            Ok(h) => h,
            Err(e) => {
                log::error!("Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} err={e}");
                return copy_error_json(e);
            }
        };
        let run_copy = move || -> String {
            let (opts, summary, report, conn) = match prepare_export_context(&handle, &raw) {
                Ok(ctx) => ctx,
                Err((fmt, msg)) => {
                    log::error!(
                        "Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} format={fmt} err={msg}"
                    );
                    return copy_error_json(format!("{fmt}: {msg}"));
                }
            };
            let fmt = opts.format.wire_name().to_string();
            let target_upid = opts.target_upid.filter(|&u| u > 0);
            let finding_count = match (opts.format.clone(), target_upid) {
                (ExportFormat::SelectedAppBugsTxt, Some(u)) => {
                    report.findings.iter().filter(|f| f.upid == Some(u)).count()
                }
                _ => report.total_findings,
            };
            let app_label = resolve_copy_app_label(&conn, &report, &opts);
            match generate_copy_payload(&conn, summary.as_ref(), &report, &opts) {
                Ok(payload) => {
                    let raw_len = payload.len();
                    let capped = truncate_for_clipboard(payload, CLIPBOARD_MAX_BYTES);
                    let truncated = raw_len > CLIPBOARD_MAX_BYTES;
                    if capped.is_empty() {
                        let msg = format!("Generated empty copy payload for {fmt}");
                        log::error!("Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} err={msg}");
                        return copy_error_json(msg);
                    }
                    let bytes = capped.len();
                    log::info!(
                        "Copy OK: format={fmt} target_upid={target_upid:?} app={app_label} bytes={bytes} raw_bytes={raw_len} findings={finding_count} truncated={truncated} ms={}",
                        started.elapsed().as_millis()
                    );
                    let res = CopyPayloadResult {
                        ok: true,
                        text: capped,
                        bytes,
                        finding_count,
                        truncated,
                        app_label,
                        error: None,
                    };
                    serde_json::to_string(&res).unwrap_or_else(|e| {
                        let msg = e.to_string();
                        log::error!("Export/Copy error: fn=nativeGenerateCopyPayload serialize err={msg}");
                        copy_error_json(msg)
                    })
                }
                Err(e) => {
                    let msg = e.to_string();
                    log::error!(
                        "Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} format={fmt} err={msg}"
                    );
                    copy_error_json(format!("{fmt}: {msg}"))
                }
            }
        };
        match std::thread::Builder::new()
            .name(String::from("ptbf-export"))
            .spawn(run_copy)
        {
            Ok(jh) => jh.join().unwrap_or_else(|_| {
                log::error!("Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} err=worker_panic");
                copy_error_json("Panic in ptbf-export worker")
            }),
            Err(e) => {
                log::error!("Export/Copy error: fn=nativeGenerateCopyPayload spawn err={e}");
                copy_error_json(format!("Failed to spawn ptbf-export thread: {e}"))
            }
        }
    }))
    .unwrap_or_else(|_| {
        log::error!("Export/Copy error: fn=nativeGenerateCopyPayload handle={handle_id} err=panic");
        copy_error_json("Panic in nativeGenerateCopyPayload")
    });
    to_jstring(&mut env, Ok(out))
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeExportToPath(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    options_json: JString,
    dest_path: JString,
) -> jstring {
    let payload = catch_unwind(AssertUnwindSafe(|| -> String {
        init_logger();
        let raw = match get_str(&mut env, &options_json) {
            Ok(s) => s,
            Err(e) => {
                log::info!("Export/Copy entry: fn=nativeExportToPath handle={handle_id} opts=<invalid>");
                log::error!("Export/Copy error: fn=nativeExportToPath handle={handle_id} err={e}");
                return export_error_json("unknown", e);
            }
        };
        log::info!("Export/Copy entry: fn=nativeExportToPath handle={handle_id} opts={raw}");
        let handle = match get_handle(handle_id) {
            Ok(h) => h,
            Err(e) => {
                log::error!("Export/Copy error: fn=nativeExportToPath handle={handle_id} err={e}");
                return export_error_json("unknown", e);
            }
        };
        let path = match get_str(&mut env, &dest_path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("Export/Copy error: fn=nativeExportToPath handle={handle_id} err={e}");
                return export_error_json("unknown", e);
            }
        };
        let run_export = move || -> String {
            let (opts, summary, report, conn) = match prepare_export_context(&handle, &raw) {
                Ok(ctx) => ctx,
                Err((fmt, msg)) => {
                    log::error!(
                        "Export/Copy error: fn=nativeExportToPath handle={handle_id} format={fmt} err={msg}"
                    );
                    return export_error_json(&fmt, msg);
                }
            };
            let fmt = opts.format.wire_name().to_string();
            match export_to_path(&conn, summary.as_ref(), &report, &opts, &path) {
                Ok(res) => serde_json::to_string(&res).unwrap_or_else(|e| {
                    let msg = e.to_string();
                    log::error!("Export/Copy error: fn=nativeExportToPath serialize err={msg}");
                    export_error_json(&fmt, msg)
                }),
                Err(e) => {
                    let msg = e.to_string();
                    log::error!(
                        "Export/Copy error: fn=nativeExportToPath handle={handle_id} format={fmt} path={path} err={msg}"
                    );
                    export_error_json(&fmt, msg)
                }
            }
        };
        match std::thread::Builder::new()
            .name(String::from("ptbf-export"))
            .spawn(run_export)
        {
            Ok(jh) => jh.join().unwrap_or_else(|_| {
                log::error!("Export/Copy error: fn=nativeExportToPath handle={handle_id} err=worker_panic");
                export_error_json("unknown", "Panic in ptbf-export worker")
            }),
            Err(e) => {
                log::error!("Export/Copy error: fn=nativeExportToPath spawn err={e}");
                export_error_json("unknown", format!("Failed to spawn ptbf-export thread: {e}"))
            }
        }
    }))
    .unwrap_or_else(|_| {
        log::error!("Export/Copy error: fn=nativeExportToPath handle={handle_id} err=panic");
        export_error_json("unknown", "Panic in nativeExportToPath")
    });
    to_jstring(&mut env, Ok(payload))
}

#[no_mangle]
pub extern "system" fn Java_com_perfetto_ptbugfinder_nativebridge_NativeRustBridge_nativeExportToFd(
    mut env: JNIEnv,
    _class: JClass,
    handle_id: jlong,
    options_json: JString,
    out_fd: jint,
) -> jstring {
    let payload = catch_unwind(AssertUnwindSafe(|| -> String {
        init_logger();
        let raw = match get_str(&mut env, &options_json) {
            Ok(s) => s,
            Err(e) => {
                log::info!("Export/Copy entry: fn=nativeExportToFd handle={handle_id} opts=<invalid>");
                log::error!("Export/Copy error: fn=nativeExportToFd handle={handle_id} err={e}");
                return export_error_json("unknown", e);
            }
        };
        log::info!("Export/Copy entry: fn=nativeExportToFd handle={handle_id} opts={raw}");
        let handle = match get_handle(handle_id) {
            Ok(h) => h,
            Err(e) => {
                log::error!("Export/Copy error: fn=nativeExportToFd handle={handle_id} err={e}");
                return export_error_json("unknown", e);
            }
        };
        let (opts, summary, report, conn) = match prepare_export_context(&handle, &raw) {
            Ok(ctx) => ctx,
            Err((fmt, msg)) => {
                log::error!(
                    "Export/Copy error: fn=nativeExportToFd handle={handle_id} format={fmt} err={msg}"
                );
                return export_error_json(&fmt, msg);
            }
        };
        let fmt = opts.format.wire_name().to_string();
        match export_to_fd(&conn, summary.as_ref(), &report, &opts, out_fd) {
            Ok(res) => serde_json::to_string(&res).unwrap_or_else(|e| {
                let msg = e.to_string();
                log::error!("Export/Copy error: fn=nativeExportToFd serialize err={msg}");
                export_error_json(&fmt, msg)
            }),
            Err(e) => {
                let msg = e.to_string();
                log::error!(
                    "Export/Copy error: fn=nativeExportToFd handle={handle_id} format={fmt} fd={out_fd} err={msg}"
                );
                export_error_json(&fmt, msg)
            }
        }
    }))
    .unwrap_or_else(|_| {
        log::error!("Export/Copy error: fn=nativeExportToFd handle={handle_id} err=panic");
        export_error_json("unknown", "Panic in nativeExportToFd")
    });
    to_jstring(&mut env, Ok(payload))
}

fn filter_report_to_upid(report: AnalysisReport, target_upid: i64) -> AnalysisReport {
    let findings: Vec<_> = report
        .findings
        .into_iter()
        .filter(|f| f.upid == Some(target_upid))
        .collect();
    let mut crit = 0usize;
    let mut high = 0usize;
    let mut med = 0usize;
    let mut low = 0usize;
    for f in &findings {
        match f.severity {
            crate::models::Severity::Critical => crit += 1,
            crate::models::Severity::High => high += 1,
            crate::models::Severity::Medium => med += 1,
            crate::models::Severity::Low => low += 1,
        }
    }
    let refs: Vec<&_> = findings.iter().collect();
    let top_improvements = crate::analyzer::bug_finder::build_top_improvements_from_refs(&refs);
    let health_score = report
        .app_health_scores
        .iter()
        .find(|h| h.upid == target_upid)
        .map(|h| h.health_score)
        .unwrap_or_else(|| crate::analyzer::bug_finder::compute_health_score(crit, high, med, low));
    AnalysisReport {
        health_score,
        target_upid: Some(target_upid),
        total_findings: findings.len(),
        critical_count: crit,
        high_count: high,
        medium_count: med,
        low_count: low,
        findings,
        top_improvements,
        app_health_scores: report.app_health_scores,
    }
}

fn resolve_export_report(
    handle: &TraceHandle,
    cached: Option<AnalysisReport>,
    opts: &ExportOptions,
) -> Result<AnalysisReport, String> {
    let scan_done = handle.bug_scan_state.load(Ordering::Acquire) == BUG_SCAN_DONE;
    let target_opt = opts.target_upid.filter(|&u| u > 0);
    let cache_key = if matches!(opts.format, ExportFormat::AllAppsBugsTxt) {
        0
    } else {
        target_opt.unwrap_or(0)
    };

    // O(1) lookup in per-upid scan cache before running or filtering any report.
    if let Ok(cache) = handle.cached_scans.lock() {
        if let Some(hit) = cache.get(&cache_key) {
            if scan_done || cache_key > 0 || !hit.findings.is_empty() {
                return Ok(hit.clone());
            }
        }
        if cache_key > 0 && scan_done {
            if let Some(global) = cache.get(&0) {
                let isolated = filter_report_to_upid(global.clone(), cache_key);
                drop(cache);
                if let Ok(mut cache_w) = handle.cached_scans.lock() {
                    cache_w.insert(cache_key, isolated.clone());
                }
                return Ok(isolated);
            }
        }
    }

    match opts.format {
        ExportFormat::AllAppsBugsTxt => match cached {
            Some(r) if r.target_upid.is_none() && (scan_done || !r.findings.is_empty()) => {
                if let Ok(mut cache_w) = handle.cached_scans.lock() {
                    cache_w.insert(0, r.clone());
                }
                Ok(r)
            }
            _ => ensure_report(handle, None, None, None),
        },
        _ => match target_opt {
            Some(target) => match cached {
                Some(r) if r.target_upid == Some(target) && (scan_done || !r.findings.is_empty()) => {
                    if let Ok(mut cache_w) = handle.cached_scans.lock() {
                        cache_w.insert(target, r.clone());
                    }
                    Ok(r)
                }
                // Fast O(N) in-memory isolation from an already-completed global scan (avoids re-running 8 Rayon workers!).
                Some(r) if r.target_upid.is_none() && scan_done => {
                    let isolated = filter_report_to_upid(r, target);
                    if let Ok(mut cache_w) = handle.cached_scans.lock() {
                        cache_w.insert(target, isolated.clone());
                    }
                    Ok(isolated)
                }
                _ => ensure_report(handle, Some(target), None, None),
            },
            None => match cached {
                Some(r) if scan_done || !r.findings.is_empty() => {
                    if let Ok(mut cache_w) = handle.cached_scans.lock() {
                        cache_w.insert(0, r.clone());
                    }
                    Ok(r)
                }
                _ => ensure_report(handle, None, None, None),
            },
        },
    }
}
