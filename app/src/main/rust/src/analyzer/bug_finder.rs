//! Parallel (`rayon`) automated Android app bug, crash, jank, ANR, memory-leak,
//! startup, logcat, and Android 17 readiness analyzer.

use std::path::Path;

use ahash::{AHashMap, AHashSet};
use rayon::prelude::*;
use rusqlite::{params, Connection};

use crate::db::open_readonly_at;
use crate::models::{
    decode_jank_type_label, format_compact_dur, format_compact_rel_time,
    format_finding_short_subtitle, is_effective_frame_jank, is_real_jank_type, shared_rayon_pool,
    AnalysisReport, AppHealthScore, BugFinding, EngineResult, ImprovementItem, RuntimeMemoryBudget,
    Severity,
};

const SLICE_LOOKBACK_NS: i64 = 15_000_000_000;
const STATE_LOOKBACK_NS: i64 = 30_000_000_000;
const BG_FREEZE_TAIL_WINDOW_NS: i64 = 5_000_000_000;
const BG_TEARDOWN_FRAME_WINDOW_NS: i64 = 4_000_000_000;
const COMPOSE_NESTED_TOLERANCE_NS: i64 = 2_000_000;
const MAX_TRACK_IN_CLAUSE: usize = 500;

#[derive(Clone, Copy)]
struct AnalysisScope {
    upid: Option<i64>,
    ts_start: Option<i64>,
    ts_end: Option<i64>,
    trace_min_ts: i64,
    trace_max_ts: i64,
    max_valid_dur_ns: i64,
    warning_rss_bytes: u64,
}

impl AnalysisScope {
    fn slice_filter(&self, alias: &str) -> String {
        let mut conds = Vec::new();
        if let Some(u) = self.upid.filter(|&u| u > 0) {
            conds.push(format!("{alias}.upid = {u} AND {alias}.upid > 0"));
        }
        if let Some(t0) = self.ts_start {
            let seek_lo = t0.saturating_sub(SLICE_LOOKBACK_NS);
            conds.push(format!("{alias}.ts >= {seek_lo}"));
            conds.push(format!("({alias}.ts + {alias}.dur) > {t0}"));
        }
        if let Some(t1) = self.ts_end {
            conds.push(format!("{alias}.ts < {t1}"));
        }
        conds.join(" AND ")
    }

    fn state_filter(&self, alias: &str, upid_col: &str) -> String {
        let mut conds = Vec::new();
        if let Some(u) = self.upid.filter(|&u| u > 0) {
            conds.push(format!("{upid_col} = {u} AND {upid_col} > 0"));
        }
        if let Some(t0) = self.ts_start {
            let seek_lo = t0.saturating_sub(STATE_LOOKBACK_NS);
            conds.push(format!("{alias}.ts >= {seek_lo}"));
            conds.push(format!("({alias}.ts + {alias}.dur) > {t0}"));
        }
        if let Some(t1) = self.ts_end {
            conds.push(format!("{alias}.ts < {t1}"));
        }
        conds.join(" AND ")
    }

    fn simple_filter(&self, ts_col: &str, upid_col: &str) -> String {
        let mut conds = Vec::new();
        if let Some(u) = self.upid.filter(|&u| u > 0) {
            conds.push(format!("{upid_col} = {u} AND {upid_col} > 0"));
        }
        if let Some(t0) = self.ts_start {
            conds.push(format!("{ts_col} >= {t0}"));
        }
        if let Some(t1) = self.ts_end {
            conds.push(format!("{ts_col} <= {t1}"));
        }
        conds.join(" AND ")
    }
}

/// Fetches thread/async track IDs for a single process so `slice` queries hit `idx_slice_track_ts`.
fn slice_track_ids_for_upid(conn: &Connection, upid: i64) -> Vec<i64> {
    let mut ids = Vec::new();
    if upid <= 0 {
        return ids;
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id FROM track WHERE upid = ?1 AND track_type IN ('thread', 'async') LIMIT 501",
    ) {
        if let Ok(mut rows) = stmt.query(params![upid]) {
            while let Ok(Some(r)) = rows.next() {
                if let Ok(id) = r.get::<_, i64>(0) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Fetches `track.id` values for main and RenderThread tracks so I/O/lock detectors use `idx_slice_track_ts`.
fn main_and_render_track_ids(conn: &Connection, upid: Option<i64>) -> Vec<i64> {
    let mut ids = Vec::new();
    let sql = match upid.filter(|&u| u > 0) {
        Some(u) => format!(
            "SELECT tr.id FROM track tr
             JOIN thread t ON t.utid = tr.utid
             WHERE tr.track_type = 'thread' AND tr.upid = {u}
               AND (t.is_main_thread = 1 OR t.name LIKE '%RenderThread%')
             LIMIT 501"
        ),
        None => String::from(
            "SELECT tr.id FROM track tr
             JOIN thread t ON t.utid = tr.utid
             WHERE tr.track_type = 'thread' AND COALESCE(tr.upid, 0) > 0
               AND (t.is_main_thread = 1 OR t.name LIKE '%RenderThread%')
             LIMIT 501",
        ),
    };
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(r)) = rows.next() {
                if let Ok(id) = r.get::<_, i64>(0) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Builds a `slice` filter clause that prefers `track_id IN (...)` on `idx_slice_track_ts` when scoped.
fn slice_scope_clause(conn: &Connection, scope: AnalysisScope, alias: &str) -> String {
    let mut conds = Vec::new();
    if let Some(u) = scope.upid.filter(|&u| u > 0) {
        let track_ids = slice_track_ids_for_upid(conn, u);
        if !track_ids.is_empty() && track_ids.len() <= MAX_TRACK_IN_CLAUSE {
            let csv = track_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            conds.push(format!("{alias}.track_id IN ({csv})"));
        }
        conds.push(format!("{alias}.upid = {u} AND {alias}.upid > 0"));
    }
    if let Some(t0) = scope.ts_start {
        let seek_lo = t0.saturating_sub(SLICE_LOOKBACK_NS);
        conds.push(format!("{alias}.ts >= {seek_lo}"));
        conds.push(format!("({alias}.ts + {alias}.dur) > {t0}"));
    }
    if let Some(t1) = scope.ts_end {
        conds.push(format!("{alias}.ts < {t1}"));
    }
    conds.join(" AND ")
}

/// Runs all 8 deterministic bug/optimization detectors in parallel via `rayon` using
/// lock-free WAL read-only SQLite connections.
pub fn analyze_trace(
    db_path: &Path,
    budget: RuntimeMemoryBudget,
    start_ts_ns: i64,
    end_ts_ns: i64,
    target_upid: Option<i64>,
    ts_start: Option<i64>,
    ts_end: Option<i64>,
) -> EngineResult<AnalysisReport> {
    let trace_min_ts = if start_ts_ns > 0 { start_ts_ns } else { 0 };
    let trace_max_ts = if end_ts_ns > start_ts_ns && end_ts_ns > 0 {
        end_ts_ns
    } else {
        0
    };
    let max_valid_dur_ns = if end_ts_ns > start_ts_ns && start_ts_ns > 0 {
        (end_ts_ns - start_ts_ns).max(1)
    } else {
        86_400_000_000_000
    };
    let target_upid = target_upid.filter(|&u| u > 0);
    let scope = AnalysisScope {
        upid: target_upid,
        ts_start,
        ts_end,
        trace_min_ts,
        trace_max_ts,
        max_valid_dur_ns,
        warning_rss_bytes: budget.app_warning_rss_bytes,
    };

    type DetectorFn = fn(&Connection, AnalysisScope) -> EngineResult<Vec<BugFinding>>;
    let detectors: Vec<DetectorFn> = vec![
        detect_anrs_and_main_thread_stalls,
        detect_jank_compose_and_gpu,
        detect_binder_ipc_and_floods,
        detect_io_sqlite_and_locks,
        detect_memory_leaks_and_gc,
        detect_startup_bottlenecks,
        detect_logcat_crashes_and_spam,
        detect_cpu_thermal_and_overhead,
    ];

    // Reuse the single shared bounded 2-thread `ptbf-work-*` pool (nice +10) so
    // repeated scans never spawn extra OS threads or starve Android's UI thread.
    let results: Vec<EngineResult<Vec<BugFinding>>> = match shared_rayon_pool() {
        Some(pool) => pool.install(|| {
            detectors
                .par_iter()
                .map(|detector| {
                    let conn = open_readonly_at(db_path, budget, start_ts_ns, end_ts_ns)?;
                    detector(&conn, scope)
                })
                .collect()
        }),
        None => detectors
            .iter()
            .map(|detector| {
                let conn = open_readonly_at(db_path, budget, start_ts_ns, end_ts_ns)?;
                detector(&conn, scope)
            })
            .collect(),
    };

    let mut findings: Vec<BugFinding> = Vec::new();
    for res in results {
        match res {
            Ok(mut batch) => findings.append(&mut batch),
            Err(err) => {
                log::warn!("Bug detector warning: {err}");
            }
        }
    }

    // Resolve any missing upid/package_name and build per-app health scores.
    let mut app_health_scores = Vec::new();
    if let Ok(conn) = open_readonly_at(db_path, budget, start_ts_ns, end_ts_ns) {
        let mut proc_info: AHashMap<i64, (i32, String, String, bool)> = AHashMap::new();
        let mut pid_to_upid: AHashMap<i32, i64> = AHashMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT upid, pid, COALESCE(package_name, ''), COALESCE(name, ''), is_android_app FROM process",
        ) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(upid), Ok(pid), Ok(pkg), Ok(name), Ok(is_app_i)) = (
                        r.get::<_, i64>(0),
                        r.get::<_, i32>(1),
                        r.get::<_, String>(2),
                        r.get::<_, String>(3),
                        r.get::<_, i32>(4),
                    ) {
                        let disp = if !pkg.is_empty() {
                            pkg.clone()
                        } else if !name.is_empty() {
                            name
                        } else {
                            format!("pid_{pid}")
                        };
                        proc_info.insert(upid, (pid, pkg, disp, is_app_i != 0));
                        if pid > 0 && upid > 0 {
                            pid_to_upid.insert(pid, upid);
                        }
                    }
                }
            };
        }
        let mut tid_to_upid: AHashMap<i32, i64> = AHashMap::new();
        let mut real_thread_names: AHashMap<i32, String> = AHashMap::new();
        let mut main_tids: AHashMap<(i64, i32), bool> = AHashMap::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT tid, upid, COALESCE(name, ''), is_main_thread FROM thread")
        {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(tid), Ok(upid), Ok(tname), Ok(is_main_i)) = (
                        r.get::<_, i32>(0),
                        r.get::<_, i64>(1),
                        r.get::<_, String>(2),
                        r.get::<_, i32>(3),
                    ) {
                        if upid > 0 {
                            tid_to_upid.insert(tid, upid);
                        }
                        if is_main_i != 0 && upid > 0 && tid > 0 {
                            main_tids.insert((upid, tid), true);
                        }
                        if is_main_i != 0 {
                            real_thread_names.insert(tid, String::from("main"));
                        } else if !tname.is_empty() && !tname.starts_with("tid_") {
                            real_thread_names.insert(tid, tname);
                        }
                    }
                }
            };
        }

        for f in &mut findings {
            if f.upid.is_none() || f.upid == Some(0) {
                if f.tid > 0 {
                    f.upid = tid_to_upid
                        .get(&f.tid)
                        .or_else(|| pid_to_upid.get(&f.tid))
                        .copied()
                        .filter(|&u| u > 0);
                }
            }
            if f.package_name.is_empty() {
                if let Some(u) = f.upid.filter(|&u| u > 0) {
                    if let Some((_pid, pkg, disp, _is_app)) = proc_info.get(&u) {
                        f.package_name = if !pkg.is_empty() {
                            pkg.clone()
                        } else {
                            disp.clone()
                        };
                    }
                }
            }
            // Enforce canonical "main" whenever tid == process.pid (is_main_thread == 1),
            // never exposing a truncated 15-byte kernel comm like "tto.ptbugfinder".
            let is_main_match = if let Some(u) = f.upid.filter(|&u| u > 0) {
                main_tids.get(&(u, f.tid)).copied().unwrap_or(false)
                    || proc_info
                        .get(&u)
                        .map(|(pid, _, _, _)| *pid > 0 && f.tid == *pid)
                        .unwrap_or(false)
            } else {
                false
            };
            if is_main_match {
                f.thread_name = String::from("main");
            } else if f.thread_name.is_empty() || f.thread_name.starts_with("tid_") {
                if let Some(real) = real_thread_names.get(&f.tid) {
                    f.thread_name = real.clone();
                }
            }
        }

        // Strict single-app isolation double-assert: NEVER allow upid=0, None, or foreign apps.
        if let Some(req_upid) = target_upid {
            findings.retain(|f| f.upid == Some(req_upid));
        }

        let mut per_app: AHashMap<i64, (usize, usize, usize, usize)> = AHashMap::new();
        for f in &findings {
            if let Some(u) = f.upid.filter(|&u| u > 0) {
                let entry = per_app.entry(u).or_insert((0, 0, 0, 0));
                match f.severity {
                    Severity::Critical => entry.0 += 1,
                    Severity::High => entry.1 += 1,
                    Severity::Medium => entry.2 += 1,
                    Severity::Low => entry.3 += 1,
                }
            }
        }

        for (upid, (c, h, m, l)) in per_app {
            let (pid, pkg, disp, is_android_app) = proc_info
                .get(&upid)
                .cloned()
                .unwrap_or((0, String::new(), format!("upid_{upid}"), false));
            app_health_scores.push(AppHealthScore {
                upid,
                pid,
                package_name: if !pkg.is_empty() { pkg } else { disp.clone() },
                display_name: disp,
                is_android_app,
                health_score: compute_health_score(c, h, m, l),
                total_findings: c + h + m + l,
                critical_count: c,
                high_count: h,
                medium_count: m,
                low_count: l,
            });
        }
        app_health_scores.sort_by(|a, b| {
            b.is_android_app
                .cmp(&a.is_android_app)
                .then_with(|| a.health_score.cmp(&b.health_score))
                .then_with(|| b.total_findings.cmp(&a.total_findings))
                .then_with(|| a.pid.cmp(&b.pid))
        });
    }

    // Final strict isolation guard (defense-in-depth if DB open failed above).
    if let Some(req_upid) = target_upid {
        findings.retain(|f| f.upid == Some(req_upid));
        app_health_scores.retain(|h| h.upid == req_upid);
    }

    // Sort highest severity first, then longest duration.
    findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| b.dur_ns.cmp(&a.dur_ns))
    });

    // Deduplicate repeated identical findings (keep worst instance and note repeat count).
    findings = dedup_findings(findings);
    crate::models::purge_allocator_pages();

    // Assign stable sequential IDs and pre-format compact UI display strings after merge & dedup.
    for (i, f) in findings.iter_mut().enumerate() {
        f.id = format!("PTB-{:04}", i + 1);
        f.formatted_time = format_compact_rel_time(f.ts_ns, trace_min_ts);
        f.formatted_dur = format_compact_dur(f.dur_ns);
        f.short_subtitle = format_finding_short_subtitle(
            &f.thread_name,
            f.tid,
            &f.formatted_time,
            &f.formatted_dur,
        );
    }

    let mut critical_count = 0usize;
    let mut high_count = 0usize;
    let mut medium_count = 0usize;
    let mut low_count = 0usize;

    for f in &findings {
        match f.severity {
            Severity::Critical => critical_count += 1,
            Severity::High => high_count += 1,
            Severity::Medium => medium_count += 1,
            Severity::Low => low_count += 1,
        }
    }
    let health_score = compute_health_score(critical_count, high_count, medium_count, low_count);

    let top_improvements = build_top_improvements(&findings);

    Ok(AnalysisReport {
        health_score,
        target_upid,
        total_findings: findings.len(),
        critical_count,
        high_count,
        medium_count,
        low_count,
        findings,
        top_improvements,
        app_health_scores,
    })
}

/// Logarithmic diminishing-returns health score in `[0, 100]` so noisy traces do not collapse to 0.
pub fn compute_health_score(crit: usize, high: usize, med: usize, low: usize) -> u8 {
    let c = (10.5_f64 * ((1 + crit) as f64).ln()).min(35.0);
    let h = (6.5_f64 * ((1 + high) as f64).ln()).min(30.0);
    let m = (3.8_f64 * ((1 + med) as f64).ln()).min(20.0);
    let l = (2.2_f64 * ((1 + low) as f64).ln()).min(15.0);
    (100.0 - c - h - m - l).round().clamp(0.0, 100.0) as u8
}

fn finding_dedup_stem(title: &str) -> &str {
    title.split(" (").next().unwrap_or(title)
}

fn is_recomposer_parent_finding(f: &BugFinding) -> bool {
    f.title.contains("Recomposer:recompose")
        || f.evidence_summary.contains("Recomposer:recompose")
}

fn is_nested_compose_child_finding(f: &BugFinding) -> bool {
    !is_recomposer_parent_finding(f)
        && (f.title.contains("Compose:recompose")
            || f.title.contains("Compose:applyChanges")
            || f.evidence_summary.contains("Compose:recompose")
            || f.evidence_summary.contains("Compose:applyChanges"))
}

fn dedup_findings(sorted: Vec<BugFinding>) -> Vec<BugFinding> {
    // Pass 0: Collect enclosing `Recomposer:recompose` spans per `(upid, tid)` so nested child
    // `Compose:recompose` / `Compose:applyChanges` findings are suppressed (standalone ones
    // inside e.g. `AndroidOwner:measureAndLayout` remain intact).
    let mut recomposer_spans: AHashMap<(Option<i64>, i32), Vec<(i64, i64)>> = AHashMap::new();
    for f in &sorted {
        if f.dur_ns > 0 && is_recomposer_parent_finding(f) {
            recomposer_spans
                .entry((f.upid, f.tid))
                .or_default()
                .push((f.ts_ns, f.ts_ns.saturating_add(f.dur_ns)));
        }
    }

    // Pass 1: Strict cross-category deduplication by exact `(tid, ts_ns)` for thread-state/runnable
    // stalls so the same underlying event is never emitted twice under different categories.
    let mut seen_tid_ts: AHashSet<(i32, i64)> = AHashSet::new();
    let mut index_by_key: AHashMap<(String, Option<i64>, i32, String), usize> = AHashMap::new();
    let mut counts: Vec<usize> = Vec::new();
    let mut out: Vec<BugFinding> = Vec::new();
    for f in sorted {
        if f.dur_ns >= 0 && is_nested_compose_child_finding(&f) {
            let f_end = f.ts_ns.saturating_add(f.dur_ns);
            let covered_by_recomposer = recomposer_spans
                .get(&(f.upid, f.tid))
                .map(|spans| {
                    spans
                        .iter()
                        .any(|&(p_start, p_end)| {
                            f.ts_ns >= p_start.saturating_sub(COMPOSE_NESTED_TOLERANCE_NS)
                                && f_end <= p_end.saturating_add(COMPOSE_NESTED_TOLERANCE_NS)
                        })
                })
                .unwrap_or(false);
            if covered_by_recomposer {
                continue;
            }
        }
        if f.slice_id.is_none()
            && f.tid > 0
            && f.ts_ns > 0
            && (f.category == "ANR & Main-Thread Stalls"
                || f.category == "CPU, Thermal & Threading")
            && !seen_tid_ts.insert((f.tid, f.ts_ns))
        {
            continue;
        }
        let stem = finding_dedup_stem(&f.title).to_string();
        let key = (f.category.clone(), f.upid, f.tid, stem);
        if let Some(&idx) = index_by_key.get(&key) {
            counts[idx] += 1;
        } else {
            let idx = out.len();
            index_by_key.insert(key, idx);
            counts.push(1);
            out.push(f);
        }
    }
    for (i, c) in counts.into_iter().enumerate() {
        if c > 1 {
            out[i]
                .evidence_summary
                .push_str(&format!(" ({c} similar occurrences in trace)"));
        }
    }
    out
}

/// Returns true for ART/Binder background daemon threads that should never produce standalone
/// `[High]` CPU-starvation findings on their own (they are only surfaced inside a collapsed
/// multi-thread burst or when `main`/`RenderThread`/`ptbf-vk-render` is also impacted).
#[inline]
fn is_background_daemon_thread(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("finalizerwatchd")
        || lower.starts_with("finalizerdaemon")
        || lower.starts_with("jit thread pool")
        || lower.starts_with("profile saver")
        || lower.starts_with("binder:")
}

/// Returns true for latency-critical UI/rendering threads.
#[inline]
fn is_critical_ui_or_render_thread(name: &str, is_main_thread: bool) -> bool {
    if is_main_thread {
        return true;
    }
    let lower = name.trim().to_ascii_lowercase();
    lower == "main"
        || lower == "renderthread"
        || lower.contains("renderthread")
        || lower == "ptbf-vk-render"
        || lower.starts_with("ptbf-vk-")
}

/// Filters orphan `tid`s whose resolved name equals a 15-byte truncated process comm suffix
/// (e.g. `tto.ptbugfinder` for `com.perfetto.ptbugfinder`) when `tid != pid` and the thread
/// is not the verified main thread.
#[inline]
fn is_orphan_truncated_comm(
    thread_name: &str,
    tid: i32,
    proc_pid: i32,
    proc_name: &str,
    package_name: &str,
    is_main_thread: bool,
) -> bool {
    if is_main_thread || tid <= 0 || proc_pid <= 0 || tid == proc_pid {
        return false;
    }
    let t_lower = thread_name.trim().to_ascii_lowercase();
    if t_lower.len() < 10 || t_lower.len() > 15 || !t_lower.contains('.') {
        return false;
    }
    let pkg_lower = package_name.trim().to_ascii_lowercase();
    let pname_lower = proc_name.trim().to_ascii_lowercase();
    (pkg_lower.len() > t_lower.len() && pkg_lower.ends_with(&t_lower))
        || (pname_lower.len() > t_lower.len() && pname_lower.ends_with(&t_lower))
}

/// Classifies a finding into a fine-grained `sub_kind` so checklist & improvement grouping
/// strictly separates distinct root causes within the same category (e.g. `d_state_io` never
/// absorbs `slow_doframe` or `ui_sleep_block`).
pub fn classify_finding_sub_kind(f: &BugFinding) -> &'static str {
    let t = f.title.as_str();
    let rc = f.root_cause.as_str();
    match f.category.as_str() {
        "ANR & Main-Thread Stalls" => {
            if rc.contains("D-state") || t.contains("D-state") || t.contains("I/O stall") {
                "d_state_io"
            } else if rc.contains("Background Teardown Frame Stall")
                || t.contains("Background Teardown Frame Stall")
                || rc.contains("Background Freeze")
                || t.contains("Background Freeze")
            {
                "ui_sleep_block"
            } else if t.contains("Choreographer#doFrame") || t.contains("MessageQueue") {
                "slow_doframe"
            } else if rc.contains("Monitor/Lock Contention") || t.contains("monitor contention") {
                "lock_contention"
            } else if rc.contains("Sleeping")
                || t.contains("Visible Freeze")
                || t.contains("ANR Risk")
            {
                "ui_sleep_block"
            } else {
                "main_runnable"
            }
        }
        "Frame Jank & Rendering" => {
            if t.contains("Recomposer:") || t.contains("Compose:recompose") || t.contains("Compose:applyChanges") {
                "recompose"
            } else if t.contains("measureAndLayout") {
                "measure_layout"
            } else if t.contains("DrawFrame") || t.contains("syncFrameState") {
                "draw_frames"
            } else if t.contains("dequeueBuffer") || t.contains("eglSwapBuffers") {
                "dequeue_buffer"
            } else {
                "frame_jank"
            }
        }
        "Memory Leaks & GC Pressure" => {
            if t.contains("ART GC pause") || rc.contains("garbage collection") {
                "gc_pause"
            } else {
                "mem_rss"
            }
        }
        "CPU, Thermal & Threading" => {
            if t.contains("CPU starvation") && (t.contains("main") || f.thread_name == "main") {
                "main_runnable"
            } else {
                "cpu_burst"
            }
        }
        "Disk I/O & Lock Contention" => {
            if t.contains("Blocking lock") || rc.contains("lock") {
                "lock_contention"
            } else {
                "d_state_io"
            }
        }
        "App Startup Bottlenecks" => "jit_startup",
        _ => {
            if t.contains("lock") || rc.contains("Monitor/Lock Contention") {
                "lock_contention"
            } else if t.contains("D-state") || rc.contains("D-state") {
                "d_state_io"
            } else if t.contains("GC") {
                "gc_pause"
            } else {
                "cpu_burst"
            }
        }
    }
}

/// Groups findings strictly by `(category, sub_kind)` and returns
/// `(ImprovementItem, sub_kind, worst_dur_ns)` sorted by priority, total impact, and hit count.
pub fn build_grouped_improvements_from_refs(
    findings: &[&BugFinding],
) -> Vec<(ImprovementItem, &'static str, i64)> {
    let mut map: AHashMap<(String, &'static str), (Severity, usize, f64, i64, String, String)> =
        AHashMap::new();
    for f in findings {
        let sub_kind = classify_finding_sub_kind(f);
        let dur_ns = f.dur_ns.max(0);
        let key = (f.category.clone(), sub_kind);
        let entry = map.entry(key).or_insert_with(|| {
            (
                f.severity,
                0,
                0.0,
                dur_ns,
                f.title.clone(),
                f.improvement_action.clone(),
            )
        });
        if f.severity > entry.0 || (f.severity == entry.0 && dur_ns > entry.3) {
            entry.0 = f.severity;
            entry.4 = f.title.clone();
            entry.5 = f.improvement_action.clone();
        }
        if dur_ns > entry.3 {
            entry.3 = dur_ns;
        }
        entry.1 += 1;
        entry.2 += (dur_ns as f64) / 1_000_000.0;
    }

    let mut items: Vec<(ImprovementItem, &'static str, i64)> = map
        .into_iter()
        .map(
            |((category, sub_kind), (priority, count, impact_ms, worst_dur_ns, title, action))| {
                (
                    ImprovementItem {
                        rank: 0,
                        category,
                        priority,
                        title,
                        finding_count: count,
                        total_impact_ms: impact_ms,
                        action,
                    },
                    sub_kind,
                    worst_dur_ns,
                )
            },
        )
        .collect();

    items.sort_by(|a, b| {
        b.0.priority
            .cmp(&a.0.priority)
            .then_with(|| b.0.total_impact_ms.total_cmp(&a.0.total_impact_ms))
            .then_with(|| b.0.finding_count.cmp(&a.0.finding_count))
    });
    items.truncate(12);
    for (i, (item, _sk, _worst)) in items.iter_mut().enumerate() {
        item.rank = (i + 1) as u32;
    }
    items
}

pub fn build_top_improvements_from_refs(findings: &[&BugFinding]) -> Vec<ImprovementItem> {
    build_grouped_improvements_from_refs(findings)
        .into_iter()
        .map(|(item, _sk, _worst)| item)
        .collect()
}

fn build_top_improvements(findings: &[BugFinding]) -> Vec<ImprovementItem> {
    let refs: Vec<&BugFinding> = findings.iter().collect();
    build_top_improvements_from_refs(&refs)
}

/// 1. ANRs & Main-Thread Stalls (8.3ms / 16.6ms / 100ms / 500ms / 5000ms) with wait attribution.
fn detect_anrs_and_main_thread_stalls(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let mut stall_candidates: Vec<BugFinding> = Vec::new();

    let max_dur = scope.max_valid_dur_ns;
    let min_ts = scope.trace_min_ts.max(scope.ts_start.unwrap_or(0));
    let max_ts_bound = scope.ts_end.unwrap_or(i64::MAX);
    let upid_extra = match scope.upid.filter(|&u| u > 0) {
        Some(u) => format!("AND t.upid = {u} AND t.upid > 0"),
        None => String::new(),
    };
    let kthread_exclude =
        "AND LOWER(t.name) NOT LIKE 'rcu%' \
         AND LOWER(t.name) NOT LIKE 'kworker/%' \
         AND LOWER(t.name) NOT LIKE 'ksoftirqd/%' \
         AND LOWER(t.name) NOT LIKE 'migration/%' \
         AND LOWER(t.name) NOT LIKE 'watchdog/%' \
         AND LOWER(t.name) NOT LIKE 'kswapd%' \
         AND LOWER(t.name) NOT LIKE 'sugov:%' \
         AND LOWER(t.name) NOT LIKE 'irq/%' \
         AND LOWER(t.name) NOT LIKE 'fas_looper%' \
         AND LOWER(t.name) NOT LIKE 'sensors.%' \
         AND LOWER(t.name) NOT LIKE 'sensors@%' \
         AND LOWER(t.name) NOT LIKE 'sensors_%'";

    // Step 1: Collect candidate main/RenderThread utids once (typically < 100 threads).
    #[derive(Clone)]
    struct CandThread {
        tid: i32,
        tname: String,
        display_thread: String,
        upid: Option<i64>,
        pkg: String,
        is_ui_main: bool,
    }
    let mut cand_threads: AHashMap<i64, CandThread> = AHashMap::new();
    let mut cand_utids: Vec<i64> = Vec::new();
    {
        let thr_sql = format!(
            "SELECT t.utid, t.tid, t.name, t.upid, t.is_main_thread,
                    COALESCE(p.package_name, ''), COALESCE(p.name, ''), COALESCE(p.pid, 0)
             FROM thread t
             LEFT JOIN process p ON p.upid = t.upid
             WHERE (t.is_main_thread = 1 OR (p.pid > 0 AND t.tid = p.pid) OR LOWER(t.name) = 'renderthread')
               {kthread_exclude} {upid_extra}"
        );
        let mut stmt = conn.prepare(&thr_sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let utid: i64 = r.get(0)?;
            let tid: i32 = r.get(1)?;
            let tname: String = r.get(2)?;
            if crate::parser::perfetto_decoder::is_foreign_daemon_thread(&tname) {
                continue;
            }
            let upid: Option<i64> = r.get::<_, Option<i64>>(3)?.filter(|&u| u > 0);
            let is_main_flag: i32 = r.get::<_, i32>(4).unwrap_or(0);
            let pkg_only: String = r.get::<_, Option<String>>(5)?.unwrap_or_default();
            let raw_pname: String = r.get::<_, Option<String>>(6)?.unwrap_or_default();
            let pid: i32 = r.get::<_, i32>(7).unwrap_or(0);
            let is_ui_main = is_main_flag != 0 || (pid > 0 && tid == pid);
            let pkg = if !pkg_only.is_empty() { pkg_only } else { raw_pname };
            let display_thread = if is_main_flag != 0 || tname.eq_ignore_ascii_case("main") {
                String::from("main")
            } else {
                tname.clone()
            };
            cand_threads.insert(
                utid,
                CandThread {
                    tid,
                    tname,
                    display_thread,
                    upid,
                    pkg,
                    is_ui_main,
                },
            );
            cand_utids.push(utid);
        }
    }

    // Step 2: Indexed D-state / uninterruptible I/O query per candidate utid.
    // Runnable CPU starvation (`R`/`R+`/`RUNNABLE`) is owned solely by `detect_cpu_thermal_and_overhead`
    // (Single Source of Truth) so the same `(tid, ts_ns)` event is never duplicated across categories.
    if !cand_utids.is_empty() {
        let mut d_stmt = conn.prepare(
            "SELECT ts, dur, state, io_wait
             FROM thread_state
             WHERE utid = ?1
               AND ts >= ?2 AND ts <= ?3
               AND dur >= 16000000 AND dur <= ?4
               AND (state IN ('D', 'd', 'DK') OR io_wait = 1)
             ORDER BY dur DESC
             LIMIT 8",
        )?;
        for &utid in &cand_utids {
            let Some(ct) = cand_threads.get(&utid) else {
                continue;
            };
            let mut rows = d_stmt.query(params![utid, min_ts, max_ts_bound, max_dur])?;
            while let Some(r) = rows.next()? {
                let ts: i64 = r.get(0)?;
                let dur: i64 = r.get(1)?;
                let state: String = r.get(2)?;
                let io_wait: i32 = r.get(3)?;
                let ms = dur as f64 / 1_000_000.0;
                let severity = if dur >= 100_000_000 {
                    Severity::Critical
                } else {
                    Severity::High
                };
                let cause_label = "D-state Uninterruptible I/O";
                let title = format!("UI/Render I/O stall {ms:.1} ms ({cause_label})");
                stall_candidates.push(BugFinding {
                    id: String::new(),
                    severity,
                    category: String::from("ANR & Main-Thread Stalls"),
                    title,
                    ts_ns: ts,
                    dur_ns: dur,
                    thread_name: ct.display_thread.clone(),
                    tid: ct.tid,
                    slice_id: None,
                    upid: ct.upid,
                    package_name: ct.pkg.clone(),
                    evidence_summary: format!(
                        "Process '{}' thread '{}' ({}) stayed in '{}' (io_wait={io_wait}) for {ms:.2} ms.",
                        ct.pkg, ct.display_thread, ct.tname, state
                    ),
                    root_cause: cause_label.to_string(),
                    improvement_action: "Move file, SQLite, SharedPreferences/DataStore, and asset reads off Dispatchers.Main onto Dispatchers.IO.".into(),
                    formatted_time: String::new(),
                    formatted_dur: String::new(),
                    short_subtitle: String::new(),
                });
            }
        }
    }

    let mut teardown_frame_sids: AHashSet<i64> = AHashSet::new();
    // Step 3: Replace the slow correlated EXISTS scan over thread_state with a two-phase
    // indexed lookup: top 200 long active main/RenderThread slices -> idx_state_utid_ts overlap.
    if !cand_utids.is_empty() {
        let mut track_ids: Vec<i64> = Vec::new();
        for chunk in cand_utids.chunks(250) {
            let utid_csv = chunk
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let tr_sql = format!(
                "SELECT id FROM track WHERE track_type = 'thread' AND utid IN ({utid_csv})"
            );
            if let Ok(mut tstmt) = conn.prepare(&tr_sql) {
                if let Ok(mut trows) = tstmt.query([]) {
                    while let Ok(Some(r)) = trows.next() {
                        if let Ok(tid_val) = r.get::<_, i64>(0) {
                            track_ids.push(tid_val);
                        }
                    }
                }
            }
        }

        let mut active_slices: Vec<(i64, i64, i64, String, i64)> = Vec::new();
        if !track_ids.is_empty() {
            let mut slice_time_extra = String::new();
            if let Some(t0) = scope.ts_start {
                let seek_lo = t0.saturating_sub(SLICE_LOOKBACK_NS);
                slice_time_extra.push_str(&format!(" AND s.ts >= {seek_lo} AND (s.ts + s.dur) > {t0}"));
            }
            if let Some(t1) = scope.ts_end {
                slice_time_extra.push_str(&format!(" AND s.ts < {t1}"));
            }
            for chunk in track_ids.chunks(250) {
                let tr_csv = chunk
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let act_sql = format!(
                    "SELECT s.id, s.ts, s.dur, s.name, tr.utid
                     FROM slice s
                     JOIN track tr ON tr.id = s.track_id
                     WHERE s.track_id IN ({tr_csv})
                       AND COALESCE(s.is_incomplete, 0) = 0
                       AND s.dur >= 100000000
                       AND s.dur <= 30000000000
                       AND s.name NOT LIKE '%epoll%'
                       AND s.name NOT LIKE '%nativePollOnce%'
                       AND s.name NOT LIKE '%waitForever%'
                       AND s.name NOT LIKE '%Looper%'
                       AND s.name NOT LIKE '%waiting for GPU completion%'
                       {slice_time_extra}
                     ORDER BY s.dur DESC
                     LIMIT 200"
                );
                if let Ok(mut astmt) = conn.prepare(&act_sql) {
                    if let Ok(mut arows) = astmt.query([]) {
                        while let Ok(Some(r)) = arows.next() {
                            if let (Ok(sid), Ok(sts), Ok(sdur), Ok(sname), Ok(utid)) = (
                                r.get::<_, i64>(0),
                                r.get::<_, i64>(1),
                                r.get::<_, i64>(2),
                                r.get::<_, String>(3),
                                r.get::<_, i64>(4),
                            ) {
                                active_slices.push((sid, sts, sdur, sname, utid));
                            }
                        }
                    }
                }
            }
            active_slices.sort_unstable_by(|a, b| b.2.cmp(&a.2));
            active_slices.truncate(200);
        }

        let mut teardown_spans_by_upid: AHashMap<Option<i64>, Vec<(i64, i64)>> = AHashMap::new();
        if !active_slices.is_empty() && !track_ids.is_empty() && scope.trace_max_ts > 0 {
            let tail_lo = scope.trace_max_ts.saturating_sub(BG_TEARDOWN_FRAME_WINDOW_NS);
            let tail_seek_lo = tail_lo.saturating_sub(SLICE_LOOKBACK_NS);
            for chunk in track_ids.chunks(250) {
                let tr_csv = chunk
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let td_sql = format!(
                    "SELECT s.ts, s.dur, tr.utid
                     FROM slice s
                     JOIN track tr ON tr.id = s.track_id
                     WHERE s.track_id IN ({tr_csv})
                       AND COALESCE(s.is_incomplete, 0) = 0
                       AND s.ts >= {tail_seek_lo}
                       AND (s.ts + s.dur) > {tail_lo}
                       AND (
                            s.name LIKE '%setSurface%'
                            OR s.name LIKE '%clearBuffersForDisconnectLocked%'
                            OR s.name LIKE '%activityStop%'
                       )
                     LIMIT 64"
                );
                if let Ok(mut tstmt) = conn.prepare(&td_sql) {
                    if let Ok(mut trows) = tstmt.query([]) {
                        while let Ok(Some(r)) = trows.next() {
                            if let (Ok(ts), Ok(dur), Ok(utid)) = (
                                r.get::<_, i64>(0),
                                r.get::<_, i64>(1),
                                r.get::<_, i64>(2),
                            ) {
                                if let Some(ct) = cand_threads.get(&utid) {
                                    teardown_spans_by_upid
                                        .entry(ct.upid)
                                        .or_default()
                                        .push((ts, ts.saturating_add(dur.max(0))));
                                }
                            }
                        }
                    }
                }
            }
        }

        if !active_slices.is_empty() {
            let mut ov_stmt = conn.prepare(
                "SELECT ts, dur, state, io_wait
                 FROM thread_state
                 WHERE utid = ?1
                   AND ts >= ?4 AND ts < ?3 AND (ts + dur) > ?2
                   AND dur >= 100000000
                   AND (state IN ('S', 's', 'SLEEPING', 'Sleeping', 'D', 'd', 'DK') OR io_wait = 1)
                 ORDER BY dur DESC
                 LIMIT 4",
            )?;
            let mut seen_stalls: AHashSet<(i64, i64)> = AHashSet::new();
            for (sid, s_ts, s_dur, s_name, utid) in active_slices {
                let Some(ct) = cand_threads.get(&utid) else {
                    continue;
                };
                let s_end = s_ts.saturating_add(s_dur);
                let lookback = s_ts.saturating_sub(STATE_LOOKBACK_NS);
                let mut rows = ov_stmt.query(params![utid, s_ts, s_end, lookback])?;
                while let Some(r) = rows.next()? {
                    let st_ts: i64 = r.get(0)?;
                    let st_dur: i64 = r.get(1)?;
                    let state: String = r.get(2)?;
                    let io_wait: i32 = r.get(3)?;
                    let state_up = state.trim().to_ascii_uppercase();
                    let is_io = io_wait == 1 || state_up == "D";
                    // Skip normal sleeping waits on RenderThread unless uninterruptible I/O.
                    if !is_io && !ct.is_ui_main {
                        continue;
                    }
                    let ov_dur = st_ts
                        .saturating_add(st_dur)
                        .min(s_end)
                        .saturating_sub(st_ts.max(s_ts));
                    if ov_dur < 100_000_000 || !seen_stalls.insert((utid, st_ts)) {
                        continue;
                    }
                    let ms = ov_dur as f64 / 1_000_000.0;
                    let ev_ts = st_ts.max(s_ts);
                    let is_bg_teardown_slice = s_name
                        .contains("InputConnection#finishComposingTextFromImm")
                        || s_name.contains("activityStop")
                        || s_name.contains("clientTransactionExecuted");
                    let in_final_5s = scope.trace_max_ts > 0
                        && ev_ts >= scope.trace_max_ts.saturating_sub(BG_FREEZE_TAIL_WINDOW_NS);
                    let in_final_4s = scope.trace_max_ts > 0
                        && ev_ts >= scope.trace_max_ts.saturating_sub(BG_TEARDOWN_FRAME_WINDOW_NS);
                    let is_doframe_teardown = !is_io
                        && s_name.contains("Choreographer#doFrame")
                        && in_final_4s
                        && teardown_spans_by_upid
                            .get(&ct.upid)
                            .map(|spans| spans.iter().any(|&(t0, t1)| t0 < s_end && t1 > s_ts))
                            .unwrap_or(false);
                    if is_doframe_teardown {
                        teardown_frame_sids.insert(sid);
                    }
                    let is_bg_freeze = !is_io && is_bg_teardown_slice && in_final_5s;
                    let severity = if is_doframe_teardown || is_bg_freeze {
                        Severity::Medium
                    } else if is_io || ov_dur >= 500_000_000 {
                        Severity::Critical
                    } else {
                        Severity::High
                    };
                    let cause_label = if is_io {
                        "D-state Uninterruptible I/O"
                    } else if is_doframe_teardown {
                        "Background Teardown Frame Stall"
                    } else if is_bg_freeze {
                        "Background Freeze / Lifecycle Teardown"
                    } else {
                        "Sleeping While Blocked Inside Active Slice"
                    };
                    let title = if is_io {
                        format!("UI/Render I/O stall {ms:.1} ms inside '{s_name}'")
                    } else if is_doframe_teardown {
                        format!("Background Teardown Frame Stall: '{s_name}' ({ms:.1} ms)")
                    } else if is_bg_freeze {
                        format!("Background Freeze / Lifecycle Teardown: UI blocked {ms:.1} ms inside '{s_name}'")
                    } else if ov_dur >= 5_000_000_000 {
                        format!("ANR Risk: UI thread blocked {ms:.1} ms ({cause_label})")
                    } else {
                        format!("Visible Freeze: UI blocked {ms:.1} ms inside '{s_name}'")
                    };
                    let evidence_summary = if is_doframe_teardown {
                        format!(
                            "Process '{}' thread '{}' ({}) spent {ms:.2} ms in '{state}' (io_wait={io_wait}) inside '{s_name}' during the final 4s overlapping surface/activity teardown.",
                            ct.pkg, ct.display_thread, ct.tname
                        )
                    } else if is_bg_freeze {
                        format!(
                            "Process '{}' thread '{}' ({}) spent {ms:.2} ms in '{state}' (io_wait={io_wait}) inside background-teardown slice '{s_name}' in the final 5s of the trace (likely Android Cached App Freezer suspension on backgrounding).",
                            ct.pkg, ct.display_thread, ct.tname
                        )
                    } else {
                        format!(
                            "Process '{}' thread '{}' ({}) spent {ms:.2} ms in '{state}' (io_wait={io_wait}) inside active slice '{s_name}'.",
                            ct.pkg, ct.display_thread, ct.tname
                        )
                    };
                    let improvement_action = if is_io {
                        "Move file, SQLite, SharedPreferences/DataStore, and asset reads off Dispatchers.Main onto Dispatchers.IO.".into()
                    } else if is_doframe_teardown {
                        "Occurs during surface/activity teardown; ensure onPause()/surfaceDestroyed() pause rendering without blocking the main thread.".into()
                    } else if is_bg_freeze {
                        "Likely Android app-freezer suspension during backgrounding; keep Activity.onStop() strictly lock-free and avoid blocking IPC/disk work during IME or lifecycle teardown.".into()
                    } else {
                        "Inspect the enclosing active UI/lock/binder slice at this timestamp; move blocking waits off the main thread onto suspending coroutines.".into()
                    };
                    stall_candidates.push(BugFinding {
                        id: String::new(),
                        severity,
                        category: String::from("ANR & Main-Thread Stalls"),
                        title,
                        ts_ns: ev_ts,
                        dur_ns: ov_dur,
                        thread_name: ct.display_thread.clone(),
                        tid: ct.tid,
                        slice_id: Some(sid),
                        upid: ct.upid,
                        package_name: ct.pkg.clone(),
                        evidence_summary,
                        root_cause: cause_label.to_string(),
                        improvement_action,
                        formatted_time: String::new(),
                        formatted_dur: String::new(),
                        short_subtitle: String::new(),
                    });
                }
            }
        }
    }

    stall_candidates.sort_by(|a, b| b.dur_ns.cmp(&a.dur_ns));
    stall_candidates.truncate(60);
    out.extend(stall_candidates);

    // Also catch long Choreographer#doFrame / MessageQueue stalls directly from slices.
    let sf = slice_scope_clause(conn, scope, "s");
    let sf_extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let slice_sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0),
                COALESCE(s.upid, t.upid), COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         LEFT JOIN process p ON p.upid = COALESCE(s.upid, t.upid)
         WHERE s.dur >= 16600000 AND s.dur <= {max_dur}
           AND COALESCE(s.is_incomplete, 0) = 0
           {sf_extra}
           AND s.name NOT LIKE 'Choreographer#doFrame - resynced%'
           AND (s.name LIKE '%Choreographer#doFrame%' OR s.name LIKE '%monitor contention%' OR s.name LIKE '%MessageQueue%')
         ORDER BY s.dur DESC LIMIT 40"
    );
    let mut sstmt = conn.prepare(&slice_sql)?;
    let mut srows = sstmt.query([])?;
    while let Some(r) = srows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        if name.starts_with("Choreographer#doFrame - resynced")
            || teardown_frame_sids.contains(&sid)
        {
            continue;
        }
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(6)?.filter(|&u| u > 0);
        let package_name: String = r.get(7)?;
        let ms = dur as f64 / 1_000_000.0;
        let is_lock = name.to_ascii_lowercase().contains("monitor contention");
        let severity = if dur >= 500_000_000 {
            Severity::Critical
        } else if dur >= 100_000_000 || is_lock {
            Severity::High
        } else {
            Severity::Medium
        };
        out.push(BugFinding {
            id: String::new(),
            severity,
            category: String::from("ANR & Main-Thread Stalls"),
            title: format!("Slow UI slice '{name}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: Some(sid),
            upid,
            package_name,
            evidence_summary: format!("Slice '{name}' ran for {ms:.2} ms."),
            root_cause: if is_lock {
                "ART Monitor/Lock Contention blocked execution.".into()
            } else {
                "Main-thread Choreographer / MessageQueue handler overran frame budget.".into()
            },
            improvement_action: if is_lock {
                "Reduce synchronized lock scope or replace blocking locks with lock-free atomics / Mutex outside UI path.".into()
            } else {
                "Break heavy UI frame work into smaller chunks, defer non-critical work via PostFrameCallback, and hoist allocations out of hot paths.".into()
            },
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }

    Ok(out)
}

/// 2. Frame Timeline Jank, Compose Recompositions & GPU/RenderThread bottlenecks.
fn detect_jank_compose_and_gpu(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let ff = scope.simple_filter("f.ts", "f.upid");
    let ff_extra = if ff.is_empty() { String::new() } else { format!("AND {ff}") };
    let fsql = format!(
        "SELECT f.ts, f.dur, f.layer_name, f.jank_label, f.present_type, f.pid, f.gpu_composition,
                f.upid, COALESCE(NULLIF(p.package_name, ''), p.name, ''),
                f.jank_type, f.surface_frame_token, f.is_jank
         FROM frame_timeline f
         LEFT JOIN process p ON p.upid = f.upid
         WHERE f.is_expected = 0
           AND NOT ((f.jank_type & 2048) != 0 AND (f.jank_type & ~2049) = 0)
           AND (
               (f.jank_type & ~2049) != 0
               OR f.present_type = 'DROPPED'
               OR (f.present_type = 'LATE' AND f.dur > 16666667)
           )
           {ff_extra}
         ORDER BY f.dur DESC LIMIT 200"
    );
    let mut stmt = conn.prepare(&fsql)?;
    let mut rows = stmt.query([])?;

    struct DedupFrame {
        finding: BugFinding,
        layer_rank: u8,
        companions: usize,
        surface_token: i64,
    }
    let layer_rank_of = |layer: &str| -> u8 {
        if layer.contains("VRI") {
            3
        } else if layer.contains("SurfaceView") {
            2
        } else if !layer.is_empty() {
            1
        } else {
            0
        }
    };

    let mut dedup_frames: Vec<DedupFrame> = Vec::new();
    let mut idx_by_bucket: AHashMap<(Option<i64>, i64, i32), usize> = AHashMap::new();
    let mut idx_by_token: AHashMap<(Option<i64>, i64, i32), usize> = AHashMap::new();

    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let dur: i64 = r.get(1)?;
        let layer: String = r.get(2)?;
        let raw_jank_label: String = r.get(3)?;
        let ptype: String = r.get(4)?;
        let pid: i32 = r.get(5)?;
        let gpu_comp: i32 = r.get(6)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(7)?.filter(|&u| u > 0);
        let package_name: String = r.get(8)?;
        let jank_type: i32 = r.get(9)?;
        let surface_token: i64 = r.get(10)?;
        let _is_jank_i: i32 = r.get(11)?;

        // Always exclude NonAnimating-only (0x0800 / 0x0801), JANK_NONE (0x1), and Unspecified (0x0)
        // unless present_type is DROPPED or LATE with dur > 16.67 ms.
        if !is_effective_frame_jank(jank_type, &ptype, dur) {
            continue;
        }
        let jank = if is_real_jank_type(jank_type) {
            decode_jank_type_label(jank_type)
        } else if ptype == "DROPPED" {
            String::from("DroppedFrame")
        } else if ptype == "LATE" && dur > 16_666_667 {
            String::from("LatePresent")
        } else {
            let _ = raw_jank_label;
            continue;
        };
        let ms = dur as f64 / 1_000_000.0;
        let sev = if (jank.contains("AppDeadlineMissed") || jank.contains("FrameDropped"))
            && dur >= 33_000_000
        {
            Severity::High
        } else if jank.contains("BufferStuffing")
            || jank.contains("SfGpuDeadlineMissed")
            || jank.contains("AppResynced")
        {
            Severity::Medium
        } else {
            Severity::Low
        };
        let candidate = BugFinding {
            id: String::new(),
            severity: sev,
            category: String::from("Frame Jank & Rendering"),
            title: format!("Janky frame [{jank}] on '{layer}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: String::from("RenderThread/SF"),
            tid: pid,
            slice_id: None,
            upid,
            package_name,
            evidence_summary: format!(
                "present_type={ptype}, jank={jank} (0x{jank_type:x}), gpu_composition={gpu_comp}, duration={ms:.2} ms."
            ),
            root_cause: format!("Frame missed target vsync deadline due to {jank}."),
            improvement_action: "Optimize Measure/Layout/Draw work, avoid unnecessary GPU readbacks/overdraw, and keep UI+RenderThread total < 8.3 ms (120 Hz) or < 16.6 ms (60 Hz).".into(),
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        };

        let lrank = layer_rank_of(&layer);
        let bucket_key = (upid, ts / 2_000_000, jank_type);
        let existing_idx = if surface_token != 0 {
            idx_by_token
                .get(&(upid, surface_token, jank_type))
                .or_else(|| idx_by_bucket.get(&bucket_key))
                .copied()
        } else {
            idx_by_bucket.get(&bucket_key).copied()
        };

        if let Some(idx) = existing_idx {
            let entry = &mut dedup_frames[idx];
            entry.companions += 1;
            let replace = lrank > entry.layer_rank
                || (lrank == entry.layer_rank && candidate.dur_ns > entry.finding.dur_ns);
            if replace {
                entry.finding = candidate;
                entry.layer_rank = lrank;
                if surface_token != 0 {
                    entry.surface_token = surface_token;
                }
            }
        } else {
            let idx = dedup_frames.len();
            idx_by_bucket.insert(bucket_key, idx);
            if surface_token != 0 {
                idx_by_token.insert((upid, surface_token, jank_type), idx);
            }
            dedup_frames.push(DedupFrame {
                finding: candidate,
                layer_rank: lrank,
                companions: 0,
                surface_token,
            });
        }
    }

    for mut df in dedup_frames.into_iter().take(50) {
        if df.companions > 0 {
            let _ = df.surface_token;
            df.finding
                .evidence_summary
                .push_str(&format!(" (+{} companion BLAST/Surface layers)", df.companions));
        }
        out.push(df.finding);
    }

    // Compose Recomposition, measure/layout, RenderThread DrawFrame, eglSwapBuffers, ANGLE overhead.
    let sf = slice_scope_clause(conn, scope, "s");
    let sf_extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let max_dur = scope.max_valid_dur_ns;
    let sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0),
                COALESCE(s.upid, t.upid), COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         LEFT JOIN process p ON p.upid = COALESCE(s.upid, t.upid)
         WHERE s.dur >= 4000000 AND s.dur <= {max_dur}
           AND COALESCE(s.is_incomplete, 0) = 0
           {sf_extra}
           AND (
            s.name LIKE '%Recompose%'
            OR s.name LIKE '%Compose:recompose%'
            OR s.name LIKE '%AndroidOwner:measureAndLayout%'
            OR s.name LIKE '%DrawFrame%'
            OR s.name LIKE '%syncFrameState%'
            OR s.name LIKE '%dequeueBuffer%'
            OR s.name LIKE '%eglSwapBuffers%'
            OR s.name LIKE '%ANGLE%'
            OR s.name LIKE '%rx::%'
           )
         ORDER BY s.dur DESC LIMIT 200"
    );
    let mut sstmt = conn.prepare(&sql)?;
    let mut srows = sstmt.query([])?;
    let mut drawframe_bursts: AHashMap<(Option<i64>, String, i64), (BugFinding, usize)> =
        AHashMap::new();
    let mut burst_order: Vec<(Option<i64>, String, i64)> = Vec::new();
    while let Some(r) = srows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(6)?.filter(|&u| u > 0);
        let package_name: String = r.get(7)?;
        let ms = dur as f64 / 1_000_000.0;
        let is_drawframe = name.contains("DrawFrame");
        let is_render_thread = tname.contains("RenderThread");
        let is_compose = name.contains("Recompose") || name.contains("Compose:");
        let is_dequeue_buffer = name.contains("dequeueBuffer");
        if (is_drawframe || is_render_thread || is_compose || is_dequeue_buffer) && ms < 12.0 {
            continue;
        }
        let is_angle = name.contains("ANGLE") || name.contains("rx::");
        let sev = if ms >= 100.0 {
            Severity::Critical
        } else if ms >= 33.3 {
            Severity::High
        } else if ms >= 16.6 {
            Severity::Medium
        } else {
            Severity::Low
        };
        let (cause, action) = if is_angle {
            (
                "ANGLE GLES-over-Vulkan translation layer overhead detected.",
                "Migrate hot custom rendering pipelines directly to Vulkan or reduce GL state changes and draw calls.",
            )
        } else if is_compose {
            (
                "Expensive Jetpack Compose recomposition/layout pass.",
                "Stabilize state models (@Immutable/@Stable), read fast-changing state inside draw/layout lambdas (deferred reads), and key LazyColumn items.",
            )
        } else if name.contains("dequeueBuffer") || name.contains("eglSwapBuffers") {
            (
                "BufferQueue backpressure stalled RenderThread waiting on GPU/SurfaceFlinger.",
                "Reduce shader complexity, overdraw, and texture uploads per frame to unblock the swapchain buffer queue.",
            )
        } else {
            (
                "Slow RenderThread / frame-sync stage.",
                "Eliminate expensive Canvas allocations, saveLayer calls, and large synchronous bitmaps inside draw paths.",
            )
        };
        let evidence_summary = format!("Slice '{name}' took {ms:.2} ms on '{tname}'.");
        let finding = BugFinding {
            id: String::new(),
            severity: sev,
            category: String::from("Frame Jank & Rendering"),
            title: format!("Slow render slice '{name}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname.clone(),
            tid,
            slice_id: Some(sid),
            upid,
            package_name,
            evidence_summary,
            root_cause: cause.into(),
            improvement_action: action.into(),
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        };
        if is_drawframe {
            // Coalesce consecutive DrawFrame spikes within the same 500 ms burst.
            let bkey = (upid, tname, ts / 500_000_000);
            if let Some((best, extra_cnt)) = drawframe_bursts.get_mut(&bkey) {
                *extra_cnt += 1;
                if finding.dur_ns > best.dur_ns {
                    *best = finding;
                }
            } else {
                burst_order.push(bkey.clone());
                drawframe_bursts.insert(bkey, (finding, 0));
            }
        } else {
            out.push(finding);
        }
    }
    for bkey in burst_order {
        if let Some((mut finding, extra_cnt)) = drawframe_bursts.remove(&bkey) {
            if extra_cnt > 0 {
                finding.evidence_summary.push_str(&format!(
                    " (+{extra_cnt} similar DrawFrames spikes in same 500 ms burst)"
                ));
            }
            out.push(finding);
        }
    }

    Ok(out)
}

/// 3. Main-Thread Sync Binder IPC (> 4 ms) & high-frequency Binder floods.
fn detect_binder_ipc_and_floods(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let bf = scope.simple_filter("b.ts", "b.client_upid");
    let extra = if bf.is_empty() { String::new() } else { format!("AND {bf}") };

    let sql = format!(
        "SELECT b.ts, b.dur, b.server_pid, b.interface_name, t.name, t.tid,
                COALESCE(sp.name, 'pid_' || b.server_pid),
                b.client_upid, COALESCE(NULLIF(cp.package_name, ''), cp.name, '')
         FROM binder_txns b
         JOIN thread t ON t.utid = b.client_utid
         LEFT JOIN process sp ON sp.pid = b.server_pid
         LEFT JOIN process cp ON cp.upid = b.client_upid
         WHERE t.is_main_thread = 1 AND b.is_reply = 0 AND b.dur >= 4000000 {extra}
         ORDER BY b.dur DESC LIMIT 50"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let dur: i64 = r.get(1)?;
        let spid: i32 = r.get(2)?;
        let iface: String = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let sname: String = r.get(6)?;
        let client_upid: Option<i64> = r.get::<_, Option<i64>>(7)?.filter(|&u| u > 0);
        let package_name: String = r.get(8)?;
        let ms = dur as f64 / 1_000_000.0;
        let sev = if ms >= 50.0 {
            Severity::Critical
        } else if ms >= 16.6 {
            Severity::High
        } else {
            Severity::Medium
        };
        out.push(BugFinding {
            id: String::new(),
            severity: sev,
            category: String::from("Binder IPC & Floods"),
            title: format!("Main-thread sync Binder to {sname} ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: None,
            upid: client_upid,
            package_name,
            evidence_summary: format!("Sync transaction {iface} -> server '{sname}' (pid {spid}) blocked UI thread for {ms:.2} ms."),
            root_cause: "Synchronous cross-process Binder IPC executed on main UI thread.".into(),
            improvement_action: "Cache repeated system service queries, move Binder calls onto a background dispatcher, or switch to async oneway callbacks.".into(),
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }

    // Binder floods: > 100 calls per process in trace slice window.
    let f_extra = if bf.is_empty() { String::new() } else { format!("AND {bf}") };
    let flood_sql = format!(
        "SELECT b.client_upid, COALESCE(NULLIF(p.package_name, ''), p.name, ''), COUNT(*) AS cnt, MIN(b.ts), MAX(b.ts)
         FROM binder_txns b
         LEFT JOIN process p ON p.upid = b.client_upid
         WHERE b.is_reply = 0 AND COALESCE(b.client_upid, 0) > 0 {f_extra}
         GROUP BY b.client_upid
         HAVING cnt >= 150
         ORDER BY cnt DESC LIMIT 10"
    );
    let mut fstmt = conn.prepare(&flood_sql)?;
    let mut frows = fstmt.query([])?;
    while let Some(r) = frows.next()? {
        let client_upid: Option<i64> = r.get::<_, Option<i64>>(0)?.filter(|&u| u > 0);
        let pkg: String = r.get(1)?;
        let cnt: i64 = r.get(2)?;
        let t0: i64 = r.get(3)?;
        let t1: i64 = r.get(4)?;
        let span_s = ((t1 - t0).max(1_000_000) as f64) / 1_000_000_000.0;
        let rate = cnt as f64 / span_s;
        if rate >= 40.0 {
            out.push(BugFinding {
                id: String::new(),
                severity: if rate >= 120.0 { Severity::High } else { Severity::Medium },
                category: String::from("Binder IPC & Floods"),
                title: format!("Binder IPC flood in '{pkg}' ({rate:.0} tx/s)"),
                ts_ns: t0,
                dur_ns: (t1 - t0).max(0),
                thread_name: pkg.clone(),
                tid: 0,
                slice_id: None,
                upid: client_upid,
                package_name: pkg,
                evidence_summary: format!("{cnt} outgoing Binder transactions over {span_s:.2} s ({rate:.1} tx/s)."),
                root_cause: "Unbatched chatty IPC calls triggering kernel binder overhead and Android 17 anomaly risk.".into(),
                improvement_action: "Batch IPC requests, memoize immutable IPC metadata, and debounce rapid state broadcasts.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        }
    }

    Ok(out)
}

/// 4. Disk I/O, SQLite, SharedPreferences & lock contention on UI / RenderThread.
fn detect_io_sqlite_and_locks(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let ui_tracks = main_and_render_track_ids(conn, scope.upid);
    let mut conds = Vec::new();
    if !ui_tracks.is_empty() && ui_tracks.len() <= MAX_TRACK_IN_CLAUSE {
        let csv = ui_tracks
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        conds.push(format!("s.track_id IN ({csv})"));
    }
    let sf = scope.slice_filter("s");
    if !sf.is_empty() {
        conds.push(sf);
    }
    let extra = if conds.is_empty() {
        String::new()
    } else {
        format!("AND {}", conds.join(" AND "))
    };

    let max_dur = scope.max_valid_dur_ns;
    let sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0), COALESCE(t.is_main_thread, 0),
                COALESCE(s.upid, t.upid), COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         LEFT JOIN process p ON p.upid = COALESCE(s.upid, t.upid)
         WHERE s.dur >= 2000000 AND s.dur <= {max_dur}
           AND COALESCE(s.is_incomplete, 0) = 0
           {extra}
           AND (t.is_main_thread = 1 OR t.name LIKE '%RenderThread%')
           AND (
            s.name LIKE '%SQLite%'
            OR s.name LIKE '%SharedPreferences%'
            OR s.name LIKE '%fs_read%'
            OR s.name LIKE '%fs_write%'
            OR s.name LIKE '%fsync%'
            OR s.name LIKE '%mutex%'
            OR s.name LIKE '%lock%'
           )
         ORDER BY s.dur DESC LIMIT 50"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        let raw_tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let is_main: i32 = r.get(6)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(7)?.filter(|&u| u > 0);
        let package_name: String = r.get(8)?;
        let tname = if is_main != 0 {
            String::from("main")
        } else {
            raw_tname
        };
        let ms = dur as f64 / 1_000_000.0;
        let is_shader_cache_save = name.contains("ShaderCache::saveToDiskLocked");
        let is_primary_rt = tname == "RenderThread";
        if is_shader_cache_save && ((!is_primary_rt && is_main == 0) || ms <= 20.0) {
            // Exclude background HWUI disk-writer ShaderCache saves and sub-20ms primary flushes.
            continue;
        }
        let is_io = name.contains("SQLite") || name.contains("SharedPreferences") || name.contains("fs_");
        let severity = if is_shader_cache_save {
            Severity::Low
        } else if ms >= 50.0 {
            Severity::High
        } else {
            Severity::Medium
        };
        out.push(BugFinding {
            id: String::new(),
            severity,
            category: String::from("Disk I/O & Lock Contention"),
            title: format!("Blocking {} on {tname}: '{name}' ({ms:.1} ms)", if is_io { "I/O" } else { "lock" }),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: Some(sid),
            upid,
            package_name,
            evidence_summary: format!("Slice '{name}' executed on latency-critical thread for {ms:.2} ms."),
            root_cause: if is_shader_cache_save {
                "HWUI disk shader cache save held ShaderCache lock > 20 ms on primary RenderThread.".into()
            } else if is_io {
                "Synchronous disk/database/preferences access on UI or RenderThread.".into()
            } else {
                "Lock contention stalled latency-critical UI or RenderThread.".into()
            },
            improvement_action: if is_shader_cache_save {
                "Informational: HWUI typically saves compiled shader caches asynchronously; reduce shader variant churn if repeated during animations.".into()
            } else if is_io {
                "Move SQLite/file I/O to Dispatchers.IO, enable WAL mode, and replace SharedPreferences commit()/reads with async DataStore.".into()
            } else {
                "Shorten critical sections and avoid holding mutexes across I/O, allocations, or callbacks.".into()
            },
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }

    Ok(out)
}

/// 5. Memory leaks (RSS/Anon/Heap upward slope), ART GC pauses, oom_score_adj, heap dominators & Android 17 RSS caps.
fn detect_memory_leaks_and_gc(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let uf = match scope.upid {
        Some(u) => format!("AND tr.upid = {u}"),
        None => String::new(),
    };
    let msql = format!(
        "SELECT tr.id, tr.name, tr.upid, COALESCE(NULLIF(p.package_name, ''), p.name, ''),
                MIN(c.value), MAX(c.value), MIN(c.ts), MAX(c.ts), COUNT(*)
         FROM counter c
         JOIN track tr ON tr.id = c.track_id
         LEFT JOIN process p ON p.upid = tr.upid
         WHERE (tr.name LIKE 'mem.rss%' OR tr.name LIKE '%Heap%') AND COALESCE(tr.upid, 0) > 0 {uf}
         GROUP BY tr.id
         HAVING COUNT(*) >= 3"
    );
    let mut stmt = conn.prepare(&msql)?;
    let mut start_stmt =
        conn.prepare("SELECT value FROM counter WHERE track_id = ?1 ORDER BY ts ASC LIMIT 1")?;
    let mut end_stmt =
        conn.prepare("SELECT value FROM counter WHERE track_id = ?1 ORDER BY ts DESC LIMIT 1")?;
    let mut rows = stmt.query([])?;
    let mb = 1024.0 * 1024.0;
    while let Some(r) = rows.next()? {
        let track_id: i64 = r.get(0)?;
        let metric: String = r.get(1)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(2)?.filter(|&u| u > 0);
        let pkg: String = r.get(3)?;
        let min_v: f64 = r.get(4)?;
        let max_v: f64 = r.get(5)?;
        let t0: i64 = r.get(6)?;
        let t1: i64 = r.get(7)?;
        let start_v: f64 = start_stmt
            .query_row(params![track_id], |sr| sr.get(0))
            .unwrap_or(min_v);
        let end_v: f64 = end_stmt
            .query_row(params![track_id], |er| er.get(0))
            .unwrap_or(max_v);
        let peak_delta_mb = (max_v - min_v) / mb;
        let net_retained_mb = (end_v - start_v) / mb;
        let reclaimed_mb = (max_v - end_v) / mb;
        let start_mb = start_v / mb;
        let end_mb = end_v / mb;
        let max_mb = max_v / mb;

        if peak_delta_mb >= 50.0
            && reclaimed_mb >= 0.40 * peak_delta_mb
            && net_retained_mb < 80.0
        {
            out.push(BugFinding {
                id: String::new(),
                severity: if peak_delta_mb >= 100.0 {
                    Severity::Medium
                } else {
                    Severity::Low
                },
                category: String::from("Memory Leaks & GC Pressure"),
                title: format!(
                    "Transient {metric} spike in '{pkg}' (+{peak_delta_mb:.1} MB peak, {net_retained_mb:+.1} MB net)"
                ),
                ts_ns: t0,
                dur_ns: (t1 - t0).max(0),
                thread_name: pkg.clone(),
                tid: 0,
                slice_id: None,
                upid,
                package_name: pkg.clone(),
                evidence_summary: format!(
                    "{metric} spiked from {start_mb:.1} MB to {max_mb:.1} MB (+{peak_delta_mb:.1} MB peak) then reclaimed {reclaimed_mb:.1} MB to {end_mb:.1} MB (net {net_retained_mb:+.1} MB)."
                ),
                root_cause: "Temporary allocation burst or cache/index working set that was subsequently reclaimed.".into(),
                improvement_action: "Consider tightening transient buffer or staging thresholds if peak approaches device headroom; memory was reclaimed cleanly.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        } else if net_retained_mb >= 100.0 && reclaimed_mb < 0.30 * peak_delta_mb {
            out.push(BugFinding {
                id: String::new(),
                severity: Severity::Critical,
                category: String::from("Memory Leaks & GC Pressure"),
                title: format!("Sustained {metric} leak in '{pkg}' ({net_retained_mb:+.1} MB net)"),
                ts_ns: t0,
                dur_ns: (t1 - t0).max(0),
                thread_name: pkg.clone(),
                tid: 0,
                slice_id: None,
                upid,
                package_name: pkg.clone(),
                evidence_summary: format!(
                    "{metric} climbed from {start_mb:.1} MB to {max_mb:.1} MB and ended at {end_mb:.1} MB (net {net_retained_mb:+.1} MB, reclaimed {reclaimed_mb:.1} MB) without reclamation."
                ),
                root_cause: "Possible retained reference leak, unbounded cache, or large bitmap/buffer allocation without eviction.".into(),
                improvement_action: "Capture a heap graph, inspect dominator classes, release bitmaps/listeners in Lifecycle onStop/onDestroy, and bound LRU caches.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        } else if net_retained_mb >= 24.0 && reclaimed_mb < 0.40 * peak_delta_mb {
            out.push(BugFinding {
                id: String::new(),
                severity: Severity::High,
                category: String::from("Memory Leaks & GC Pressure"),
                title: format!("Sustained {metric} growth in '{pkg}' ({net_retained_mb:+.1} MB net)"),
                ts_ns: t0,
                dur_ns: (t1 - t0).max(0),
                thread_name: pkg.clone(),
                tid: 0,
                slice_id: None,
                upid,
                package_name: pkg.clone(),
                evidence_summary: format!(
                    "{metric} climbed from {start_mb:.1} MB to {end_mb:.1} MB (peak {max_mb:.1} MB, reclaimed {reclaimed_mb:.1} MB, min {:.1} MB).",
                    min_v / mb
                ),
                root_cause: "Possible retained reference leak, unbounded cache, or large bitmap/buffer allocation without eviction.".into(),
                improvement_action: "Capture a heap graph, inspect dominator classes, release bitmaps/listeners in Lifecycle onStop/onDestroy, and bound LRU caches.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        }

        if max_v as u64 >= scope.warning_rss_bytes {
            out.push(BugFinding {
                id: String::new(),
                severity: Severity::Critical,
                category: String::from("Memory Leaks & GC Pressure"),
                title: format!("Android 17 Memory-Limit Risk: '{pkg}' RSS {max_mb:.0} MB"),
                ts_ns: t1,
                dur_ns: 0,
                thread_name: pkg.clone(),
                tid: 0,
                slice_id: None,
                upid,
                package_name: pkg,
                evidence_summary: format!(
                    "Peak {metric} ({max_mb:.0} MB) approaches device safe threshold ({:.0} MB).",
                    scope.warning_rss_bytes as f64 / (1024.0 * 1024.0)
                ),
                root_cause: "High resident memory footprint risks lmkd kill or Android 17 memory-limit enforcement.".into(),
                improvement_action: "Implement ComponentCallbacks2.onTrimMemory flushing, call madvise(MADV_DONTNEED) on mmap caches, and shrink SQLite page cache on backgrounding.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        }
    }

    // ART GC pauses
    let sf = slice_scope_clause(conn, scope, "s");
    let sf_extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let max_dur = scope.max_valid_dur_ns;
    let gc_sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0),
                COALESCE(s.upid, t.upid), COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         LEFT JOIN process p ON p.upid = COALESCE(s.upid, t.upid)
         WHERE s.dur >= 10000000 AND s.dur <= {max_dur}
           AND COALESCE(s.is_incomplete, 0) = 0
           {sf_extra}
           AND (s.name LIKE '%GC%' OR s.name LIKE '%HeapTaskDaemon%' OR s.name LIKE '%ConcurrentCopying%')
         ORDER BY s.dur DESC LIMIT 30"
    );
    let mut gstmt = conn.prepare(&gc_sql)?;
    let mut grows = gstmt.query([])?;
    while let Some(r) = grows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(6)?.filter(|&u| u > 0);
        let package_name: String = r.get(7)?;
        let ms = dur as f64 / 1_000_000.0;
        out.push(BugFinding {
            id: String::new(),
            severity: if ms >= 50.0 { Severity::High } else { Severity::Medium },
            category: String::from("Memory Leaks & GC Pressure"),
            title: format!("ART GC pause '{name}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: Some(sid),
            upid,
            package_name,
            evidence_summary: format!("GC slice '{name}' ran for {ms:.2} ms."),
            root_cause: "High allocation rate triggering garbage collection cycles during active execution.".into(),
            improvement_action: "Reuse objects/buffers in hot loops, eliminate boxing/temporary String allocations per frame, and verify R8 optimizes dead wrappers.".into(),
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }

    // Top retained ART Heap dominator classes if heap graph is present.
    let h_extra = match scope.upid {
        Some(u) => format!("WHERE h.upid = {u}"),
        None => String::from("WHERE COALESCE(h.upid, 0) > 0"),
    };
    let hsql = format!(
        "SELECT h.class_name, COUNT(*) AS objs, SUM(h.self_size) AS total_bytes,
                h.upid, COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM heap_graph_object h
         LEFT JOIN process p ON p.upid = h.upid
         {h_extra}
         GROUP BY h.upid, h.class_name
         HAVING total_bytes >= 1048576
         ORDER BY total_bytes DESC LIMIT 10"
    );
    let mut hstmt = conn.prepare(&hsql)?;
    let mut hrows = hstmt.query([])?;
    while let Some(r) = hrows.next()? {
        let cname: String = r.get(0)?;
        let objs: i64 = r.get(1)?;
        let bytes: i64 = r.get(2)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(3)?.filter(|&u| u > 0);
        let package_name: String = r.get(4)?;
        let mb = bytes as f64 / (1024.0 * 1024.0);
        out.push(BugFinding {
            id: String::new(),
            severity: if mb >= 16.0 { Severity::High } else { Severity::Medium },
            category: String::from("Memory Leaks & GC Pressure"),
            title: format!("Large retained heap class '{cname}' ({mb:.1} MB)"),
            ts_ns: 0,
            dur_ns: 0,
            thread_name: String::from("ART Heap"),
            tid: 0,
            slice_id: None,
            upid,
            package_name,
            evidence_summary: format!("{objs} live instances retaining {mb:.2} MB self size."),
            root_cause: "Dominant class occupying significant heap budget.".into(),
            improvement_action: "Inspect shortest GC root path in Flamegraph (heap_dominator mode) and ensure static/singleton caches drop unused references.".into(),
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }

    Ok(out)
}

/// 6. Cold/Warm App Startup Bottlenecks.
fn detect_startup_bottlenecks(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let sf = slice_scope_clause(conn, scope, "s");
    let extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let max_dur = scope.max_valid_dur_ns;
    let sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0),
                COALESCE(s.upid, t.upid), COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         LEFT JOIN process p ON p.upid = COALESCE(s.upid, t.upid)
         WHERE s.dur >= 15000000 AND s.dur <= {max_dur}
           AND COALESCE(s.is_incomplete, 0) = 0
           {extra}
           AND (
            s.name LIKE '%bindApplication%'
            OR s.name LIKE '%ContentProvider%'
            OR s.name LIKE '%activityStart%'
            OR s.name LIKE '%activityResume%'
            OR s.name LIKE '%inflate%'
            OR s.name LIKE '%ClassInit%'
            OR s.name LIKE '%VerifyClass%'
            OR s.name LIKE '%JIT compiling%'
           )
         ORDER BY s.dur DESC LIMIT 40"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(6)?.filter(|&u| u > 0);
        let package_name: String = r.get(7)?;
        let ms = dur as f64 / 1_000_000.0;
        let is_jit_or_class = name.contains("JIT") || name.contains("VerifyClass") || name.contains("ClassInit");
        out.push(BugFinding {
            id: String::new(),
            severity: if ms >= 250.0 { Severity::High } else if ms >= 60.0 { Severity::Medium } else { Severity::Low },
            category: String::from("App Startup Bottlenecks"),
            title: format!("Slow startup stage '{name}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: Some(sid),
            upid,
            package_name,
            evidence_summary: format!("Startup-critical slice '{name}' took {ms:.2} ms."),
            root_cause: if is_jit_or_class {
                "Cold interpreter/JIT class verification overhead during launch.".into()
            } else {
                "Heavy synchronous work inside Application/Activity launch path.".into()
            },
            improvement_action: if is_jit_or_class {
                "Ship ART Baseline Profiles and enable full R8 shrinking/repackaging to pre-compile startup hot paths.".into()
            } else {
                "Defer non-essential ContentProvider/SDK init via App Startup lazy initializers and move heavy setup off main thread.".into()
            },
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }
    Ok(out)
}

/// 7. Embedded Android Logcat Crashes, Exceptions, Android 17 violations & hot-loop log spam.
fn detect_logcat_crashes_and_spam(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let lf = scope.simple_filter("l.ts", "l.upid");
    let extra = if lf.is_empty() { String::new() } else { format!("WHERE {lf}") };

    let patterns: &[(&str, Severity, &str, &str)] = &[
        ("FATAL EXCEPTION", Severity::Critical, "Fatal JVM/Kotlin crash", "Fix the uncaught exception stack trace before deploying."),
        ("SIGSEGV", Severity::Critical, "Native segmentation fault (SIGSEGV)", "Audit native pointer lifetimes, JNI guards, and ASan/HWASan builds."),
        ("SIGABRT", Severity::Critical, "Native abort (SIGABRT)", "Check native panic/abort logs and ensure catch_unwind / try-catch wrap every JNI entry."),
        ("ANR in", Severity::Critical, "System-reported ANR", "Review main thread trace dump at this timestamp for I/O, Binder, or lock stalls."),
        ("OutOfMemoryError", Severity::Critical, "OutOfMemoryError crash", "Investigate heap dominators, bitmaps, and enforce strict memory caps on Android 17."),
        ("UnsatisfiedLinkError", Severity::Critical, "Native library load failure", "Verify ABI filters, 16 KB ELF alignment, and exact JNI method descriptor keep rules."),
        ("KeyStoreException", Severity::High, "Android KeyStore error", "Reuse ONE AES-GCM master key to avoid Android 17 ERROR_TOO_MANY_KEYS exhaustion."),
        ("FileUriExposedException", Severity::High, "Implicit URI grant violation", "Use FileProvider with explicit Intent.FLAG_GRANT_READ_URI_PERMISSION."),
        ("StrictMode", Severity::Medium, "StrictMode policy violation", "Move flagged disk/network/leaked-closable operations off the main thread."),
        ("Skipped ", Severity::Medium, "Choreographer skipped frames", "Profile coinciding UI/RenderThread slices to eliminate frame drops."),
    ];

    let sql = format!(
        "SELECT l.ts, l.tid, l.tag, l.msg, l.upid, COALESCE(NULLIF(p.package_name, ''), p.name, '')
         FROM android_logs l
         LEFT JOIN process p ON p.upid = l.upid
         {extra} ORDER BY l.ts ASC LIMIT 20000"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut tag_buckets: AHashMap<(String, i64), (usize, i64, i32, Option<i64>, String)> = AHashMap::new();
    let mut matched_hits = 0usize;

    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let tid: i32 = r.get(1)?;
        let tag: String = r.get(2)?;
        let msg: String = r.get(3)?;
        let upid: Option<i64> = r.get::<_, Option<i64>>(4)?.filter(|&u| u > 0);
        let package_name: String = r.get(5)?;

        let sec_bucket = ts / 1_000_000_000;
        let b = tag_buckets
            .entry((tag.clone(), sec_bucket))
            .or_insert_with(|| (0, ts, tid, upid, package_name.clone()));
        b.0 += 1;

        if matched_hits < 60 {
            for &(needle, sev, label, action) in patterns {
                if msg.contains(needle) {
                    matched_hits += 1;
                    out.push(BugFinding {
                        id: String::new(),
                        severity: sev,
                        category: String::from("Logcat Crashes & Errors"),
                        title: format!("{label} [{tag}]"),
                        ts_ns: ts,
                        dur_ns: 0,
                        thread_name: tag.clone(),
                        tid,
                        slice_id: None,
                        upid,
                        package_name: package_name.clone(),
                        evidence_summary: msg.chars().take(240).collect(),
                        root_cause: format!("Embedded logcat matched '{needle}'."),
                        improvement_action: action.into(),
                        formatted_time: String::new(),
                        formatted_dur: String::new(),
                        short_subtitle: String::new(),
                    });
                    break;
                }
            }
        }
    }

    for ((tag, _sec), (cnt, ts, tid, upid, package_name)) in tag_buckets {
        if cnt > 50 {
            out.push(BugFinding {
                id: String::new(),
                severity: if cnt > 200 { Severity::High } else { Severity::Medium },
                category: String::from("Logcat Crashes & Errors"),
                title: format!("Hot-loop log spam from '{tag}' ({cnt} msgs/s)"),
                ts_ns: ts,
                dur_ns: 1_000_000_000,
                thread_name: tag,
                tid,
                slice_id: None,
                upid,
                package_name,
                evidence_summary: format!("Tag emitted {cnt} log entries in a single second (threshold: 50 msg/s)."),
                root_cause: "Excessive logging inside a hot frame/network/sensor loop causing CPU & allocation churn.".into(),
                improvement_action: "Rate-limit or strip verbose/debug log calls in release builds via R8 `-assumenosideeffects`.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        }
    }

    Ok(out)
}

/// 8. CPU Starvation, Thermal Throttling (freq drop), Thread Churn & JNI overhead.
fn detect_cpu_thermal_and_overhead(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let max_dur = scope.max_valid_dur_ns;
    let min_ts = scope.trace_min_ts;
    let seek_lo = scope
        .ts_start
        .map(|t0| t0.saturating_sub(STATE_LOOKBACK_NS).max(min_ts))
        .unwrap_or(min_ts);
    let seek_hi = scope.ts_end.unwrap_or(i64::MAX);

    #[derive(Clone)]
    struct RunnableWait {
        ts_ns: i64,
        dur_ns: i64,
        display_name: String,
        tid: i32,
        upid: Option<i64>,
        package_name: String,
        is_daemon: bool,
        is_critical: bool,
    }

    // Deduplicate raw runnable events by `(tid, ts_ns)` keeping the longest duration.
    let mut dedup_events: AHashMap<(i32, i64), RunnableWait> = AHashMap::new();

    // When scoped to a single process, drive directly via `thread.utid` + `idx_state_utid_ts(utid, ts)`
    // B-Tree range seeks instead of scanning the entire `thread_state` table.
    if let Some(target_u) = scope.upid.filter(|&u| u > 0) {
        let mut scoped_threads: Vec<(i64, String, i32, String, bool, bool)> = Vec::new();
        if let Ok(mut tstmt) = conn.prepare(
            "SELECT t.utid, t.name, t.tid,
                    COALESCE(NULLIF(p.package_name, ''), p.name, ''),
                    COALESCE(t.is_main_thread, 0),
                    COALESCE(p.pid, 0),
                    COALESCE(p.name, ''),
                    COALESCE(p.package_name, '')
             FROM thread t
             LEFT JOIN process p ON p.upid = t.upid
             WHERE t.upid = ?1 AND t.upid > 0
               AND LOWER(t.name) NOT LIKE 'rcu%'
               AND LOWER(t.name) NOT LIKE 'kworker/%'
               AND LOWER(t.name) NOT LIKE 'ksoftirqd/%'
               AND LOWER(t.name) NOT LIKE 'migration/%'
               AND LOWER(t.name) NOT LIKE 'watchdog/%'
               AND LOWER(t.name) NOT LIKE 'kswapd%'
               AND LOWER(t.name) NOT LIKE 'sugov:%'
               AND LOWER(t.name) NOT LIKE 'irq/%'
               AND LOWER(t.name) NOT LIKE 'fas_looper%'
               AND LOWER(t.name) NOT LIKE 'sensors.%'
               AND LOWER(t.name) NOT LIKE 'sensors@%'
               AND LOWER(t.name) NOT LIKE 'sensors_%'",
        ) {
            if let Ok(mut trows) = tstmt.query(params![target_u]) {
                while let Ok(Some(r)) = trows.next() {
                    if let (Ok(utid), Ok(raw_tname), Ok(tid), Ok(package_label)) = (
                        r.get::<_, i64>(0),
                        r.get::<_, String>(1),
                        r.get::<_, i32>(2),
                        r.get::<_, String>(3),
                    ) {
                        if crate::parser::perfetto_decoder::is_foreign_daemon_thread(&raw_tname) {
                            continue;
                        }
                        let is_main_flag: i32 = r.get::<_, i32>(4).unwrap_or(0);
                        let proc_pid: i32 = r.get::<_, i32>(5).unwrap_or(0);
                        let proc_name: String =
                            r.get::<_, Option<String>>(6).ok().flatten().unwrap_or_default();
                        let pkg_only: String =
                            r.get::<_, Option<String>>(7).ok().flatten().unwrap_or_default();
                        let is_main = is_main_flag != 0 || (proc_pid > 0 && tid == proc_pid);
                        if is_orphan_truncated_comm(
                            &raw_tname,
                            tid,
                            proc_pid,
                            &proc_name,
                            &pkg_only,
                            is_main,
                        ) {
                            continue;
                        }
                        let display_name = if is_main {
                            String::from("main")
                        } else {
                            raw_tname
                        };
                        let is_daemon = is_background_daemon_thread(&display_name);
                        let is_critical = is_critical_ui_or_render_thread(&display_name, is_main);
                        scoped_threads.push((
                            utid,
                            display_name,
                            tid,
                            package_label,
                            is_daemon,
                            is_critical,
                        ));
                    }
                }
            }
        }
        if !scoped_threads.is_empty() {
            let mut rstmt = conn.prepare(
                "SELECT ts, dur
                 FROM thread_state
                 WHERE utid = ?1
                   AND ts >= ?2 AND ts < ?3
                   AND dur >= 10000000 AND dur <= ?4
                   AND state IN ('R', 'R+', 'Runnable', 'RUNNABLE')
                 ORDER BY dur DESC
                 LIMIT 24",
            )?;
            for (utid, display_name, tid, package_label, is_daemon, is_critical) in scoped_threads {
                let mut rows = rstmt.query(params![utid, seek_lo, seek_hi, max_dur])?;
                while let Some(r) = rows.next()? {
                    let ts: i64 = r.get(0)?;
                    let dur: i64 = r.get(1)?;
                    if let Some(t0) = scope.ts_start {
                        if ts.saturating_add(dur) <= t0 {
                            continue;
                        }
                    }
                    let ev = RunnableWait {
                        ts_ns: ts,
                        dur_ns: dur,
                        display_name: display_name.clone(),
                        tid,
                        upid: Some(target_u),
                        package_name: package_label.clone(),
                        is_daemon,
                        is_critical,
                    };
                    match dedup_events.get(&(tid, ts)) {
                        Some(prev) if prev.dur_ns >= ev.dur_ns => {}
                        _ => {
                            dedup_events.insert((tid, ts), ev);
                        }
                    }
                }
            }
        }
    } else {
        let tf = scope.state_filter("ts", "t.upid");
        let extra = if tf.is_empty() {
            String::new()
        } else {
            format!("AND {tf}")
        };
        let rsql = format!(
            "SELECT ts.ts, ts.dur, t.name, t.tid, t.upid,
                    COALESCE(NULLIF(p.package_name, ''), p.name, ''),
                    COALESCE(t.is_main_thread, 0),
                    COALESCE(p.pid, 0),
                    COALESCE(p.name, ''),
                    COALESCE(p.package_name, '')
             FROM thread_state ts
             JOIN thread t ON t.utid = ts.utid
             LEFT JOIN process p ON p.upid = t.upid
             WHERE ts.ts >= {min_ts} AND ts.dur >= 10000000 AND ts.dur <= {max_dur}
               AND ts.state IN ('R', 'R+', 'Runnable', 'RUNNABLE') {extra}
             ORDER BY ts.dur DESC LIMIT 200"
        );
        let mut stmt = conn.prepare(&rsql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let ts: i64 = r.get(0)?;
            let dur: i64 = r.get(1)?;
            let raw_tname: String = r.get(2)?;
            let tid: i32 = r.get(3)?;
            let upid: Option<i64> = r.get::<_, Option<i64>>(4)?.filter(|&u| u > 0);
            let package_label: String = r.get(5)?;
            let is_main_flag: i32 = r.get::<_, i32>(6).unwrap_or(0);
            let proc_pid: i32 = r.get::<_, i32>(7).unwrap_or(0);
            let proc_name: String = r.get::<_, Option<String>>(8)?.unwrap_or_default();
            let pkg_only: String = r.get::<_, Option<String>>(9)?.unwrap_or_default();
            let is_main = is_main_flag != 0 || (proc_pid > 0 && tid == proc_pid);
            if is_orphan_truncated_comm(&raw_tname, tid, proc_pid, &proc_name, &pkg_only, is_main) {
                continue;
            }
            let display_name = if is_main {
                String::from("main")
            } else {
                raw_tname
            };
            let is_daemon = is_background_daemon_thread(&display_name);
            let is_critical = is_critical_ui_or_render_thread(&display_name, is_main);
            let ev = RunnableWait {
                ts_ns: ts,
                dur_ns: dur,
                display_name,
                tid,
                upid,
                package_name: package_label,
                is_daemon,
                is_critical,
            };
            match dedup_events.get(&(tid, ts)) {
                Some(prev) if prev.dur_ns >= ev.dur_ns => {}
                _ => {
                    dedup_events.insert((tid, ts), ev);
                }
            }
        }
    }

    // Group all runnable waits into 250 ms burst buckets `(upid, ts_ns / 250_000_000)` and track
    // each distinct thread's worst stall inside that bucket.
    let mut bursts: AHashMap<(Option<i64>, i64), AHashMap<i32, RunnableWait>> = AHashMap::new();
    for ev in dedup_events.into_values() {
        let bucket = ev.ts_ns / 250_000_000;
        let threads_in_bucket = bursts.entry((ev.upid, bucket)).or_default();
        match threads_in_bucket.get(&ev.tid) {
            Some(prev) if prev.dur_ns >= ev.dur_ns => {}
            _ => {
                threads_in_bucket.insert(ev.tid, ev);
            }
        }
    }

    for (_key, thread_map) in bursts {
        let mut threads: Vec<RunnableWait> = thread_map.into_values().collect();
        if threads.is_empty() {
            continue;
        }
        threads.sort_by(|a, b| b.dur_ns.cmp(&a.dur_ns).then_with(|| a.ts_ns.cmp(&b.ts_ns)));
        let n_threads = threads.len();
        let has_critical = threads.iter().any(|t| t.is_critical);
        let has_non_daemon = threads.iter().any(|t| !t.is_daemon);

        if n_threads >= 2 {
            // Suppress daemon-only multi-thread bursts unless a UI/render or app worker thread is impacted.
            if !has_critical && !has_non_daemon {
                continue;
            }
            let worst = &threads[0];
            let max_ms = worst.dur_ns as f64 / 1_000_000.0;
            let mut top_parts: Vec<String> = threads
                .iter()
                .take(5)
                .map(|t| format!("{} ({:.1}ms)", t.display_name, t.dur_ns as f64 / 1_000_000.0))
                .collect();
            let suffix = if n_threads > 5 { ", ..." } else { "" };
            let evidence = format!(
                "{n_threads} threads runnable-blocked in same 250ms burst: {}{suffix}",
                top_parts.join(", ")
            );
            top_parts.clear();
            let severity = if max_ms >= 50.0 && (has_critical || n_threads >= 3) {
                Severity::High
            } else {
                Severity::Medium
            };
            out.push(BugFinding {
                id: String::new(),
                severity,
                category: String::from("CPU, Thermal & Threading"),
                title: format!(
                    "CPU core saturation burst: {n_threads} threads stalled up to {max_ms:.1} ms (worst: {})",
                    worst.display_name
                ),
                ts_ns: worst.ts_ns,
                dur_ns: worst.dur_ns,
                thread_name: worst.display_name.clone(),
                tid: worst.tid,
                slice_id: None,
                upid: worst.upid,
                package_name: worst.package_name.clone(),
                evidence_summary: evidence,
                root_cause: "All eligible CPU cores saturated or thermal throttling reduced capacity during a multi-thread scheduling burst.".into(),
                improvement_action: "Bound thread pool concurrency to Runtime.availableProcessors(), lower background priorities (Process.THREAD_PRIORITY_BACKGROUND), and adopt ADPF performance hint sessions.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        } else {
            let only = &threads[0];
            // Never emit standalone findings for background daemon threads.
            if only.is_daemon {
                continue;
            }
            let ms = only.dur_ns as f64 / 1_000_000.0;
            if only.is_critical {
                if only.dur_ns < 16_000_000 {
                    continue;
                }
                let severity = if ms >= 100.0 {
                    Severity::High
                } else {
                    Severity::Medium
                };
                out.push(BugFinding {
                    id: String::new(),
                    severity,
                    category: String::from("CPU, Thermal & Threading"),
                    title: format!("CPU starvation on {}: runnable wait {ms:.1} ms", only.display_name),
                    ts_ns: only.ts_ns,
                    dur_ns: only.dur_ns,
                    thread_name: only.display_name.clone(),
                    tid: only.tid,
                    slice_id: None,
                    upid: only.upid,
                    package_name: only.package_name.clone(),
                    evidence_summary: format!("Latency-critical thread '{}' stayed runnable (waiting for a CPU core) for {ms:.2} ms.", only.display_name),
                    root_cause: "All eligible CPU cores saturated or thermal throttling reduced capacity.".into(),
                    improvement_action: "Lower background thread priorities (Process.THREAD_PRIORITY_BACKGROUND), avoid saturating cores during UI frames, and adopt ADPF performance hint sessions.".into(),
                    formatted_time: String::new(),
                    formatted_dur: String::new(),
                    short_subtitle: String::new(),
                });
            } else if only.dur_ns >= 50_000_000 {
                out.push(BugFinding {
                    id: String::new(),
                    severity: Severity::Medium,
                    category: String::from("CPU, Thermal & Threading"),
                    title: format!("CPU starvation: '{}' runnable wait {ms:.1} ms", only.display_name),
                    ts_ns: only.ts_ns,
                    dur_ns: only.dur_ns,
                    thread_name: only.display_name.clone(),
                    tid: only.tid,
                    slice_id: None,
                    upid: only.upid,
                    package_name: only.package_name.clone(),
                    evidence_summary: format!("Thread stayed runnable (waiting for a CPU core) for {ms:.2} ms."),
                    root_cause: "All eligible CPU cores saturated or thermal throttling reduced capacity.".into(),
                    improvement_action: "Bound thread pool concurrency to Runtime.availableProcessors(), avoid busy loops, and adopt ADPF performance hint sessions.".into(),
                    formatted_time: String::new(),
                    formatted_dur: String::new(),
                    short_subtitle: String::new(),
                });
            }
        }
    }

    // CPU frequency drop check (global telemetry only — skip on single-app isolated scans).
    if scope.upid.is_none() {
        let freq_sql =
            "SELECT tr.name, MIN(c.value), MAX(c.value), MAX(c.ts)
             FROM counter c
             JOIN track tr ON tr.id = c.track_id
             WHERE tr.name LIKE 'CPU % Frequency'
             GROUP BY tr.id
             HAVING MAX(c.value) > 0 AND (MIN(c.value) / MAX(c.value)) < 0.45";
        let mut fstmt = conn.prepare(freq_sql)?;
        let mut frows = fstmt.query([])?;
        while let Some(r) = frows.next()? {
            let name: String = r.get(0)?;
            let min_f: f64 = r.get(1)?;
            let max_f: f64 = r.get(2)?;
            let ts: i64 = r.get(3)?;
            let pct = (min_f / max_f) * 100.0;
            out.push(BugFinding {
                id: String::new(),
                severity: Severity::Low,
                category: String::from("CPU, Thermal & Threading"),
                title: format!("Wide CPU frequency swing on {name} (down to {pct:.0}% peak)"),
                ts_ns: ts,
                dur_ns: 0,
                thread_name: name,
                tid: 0,
                slice_id: None,
                upid: None,
                package_name: String::new(),
                evidence_summary: format!("Frequency ranged from {min_f:.0} kHz to {max_f:.0} kHz."),
                root_cause: "Possible DVFS idle scaling or thermal throttling during sustained load.".into(),
                improvement_action: "Monitor AThermalManager headroom and shed background rendering/analysis work when thermal headroom tightens.".into(),
                formatted_time: String::new(),
                formatted_dur: String::new(),
                short_subtitle: String::new(),
            });
        }
    }

    // Excessive thread churn detection (excluding synthetic unmapped upid = 0).
    let thr_extra = match scope.upid {
        Some(u) => format!("WHERE p.upid = {u} AND p.upid > 0"),
        None => String::from("WHERE p.upid > 0"),
    };
    let churn_sql = format!(
        "SELECT p.upid, COALESCE(NULLIF(p.package_name, ''), p.name, ''), COUNT(t.utid) AS tcnt
         FROM process p
         JOIN thread t ON t.upid = p.upid
         {thr_extra}
         GROUP BY p.upid
         HAVING tcnt >= 80
         ORDER BY tcnt DESC LIMIT 10"
    );
    let mut cstmt = conn.prepare(&churn_sql)?;
    let mut crows = cstmt.query([])?;
    while let Some(r) = crows.next()? {
        let upid: Option<i64> = r.get::<_, Option<i64>>(0)?.filter(|&u| u > 0);
        let pkg: String = r.get(1)?;
        let tcnt: i64 = r.get(2)?;
        out.push(BugFinding {
            id: String::new(),
            severity: if tcnt >= 200 { Severity::High } else { Severity::Medium },
            category: String::from("CPU, Thermal & Threading"),
            title: format!("High thread count in '{pkg}' ({tcnt} threads)"),
            ts_ns: 0,
            dur_ns: 0,
            thread_name: pkg.clone(),
            tid: 0,
            slice_id: None,
            upid,
            package_name: pkg,
            evidence_summary: format!("Process spawned {tcnt} unique threads during the trace."),
            root_cause: "Unbounded executor/thread creation increasing scheduler overhead and stack memory.".into(),
            improvement_action: "Share structured Kotlin Coroutine dispatchers or bounded rayon/tokio pools instead of spawning raw threads.".into(),
            formatted_time: String::new(),
            formatted_dur: String::new(),
            short_subtitle: String::new(),
        });
    }

    Ok(out)
}
