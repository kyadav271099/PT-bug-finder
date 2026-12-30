//! Parallel (`rayon`) automated Android app bug, crash, jank, ANR, memory-leak,
//! startup, logcat, and Android 17 readiness analyzer.

use std::path::Path;

use ahash::AHashMap;
use rayon::prelude::*;
use rusqlite::{params, Connection};

use crate::db::open_readonly_at;
use crate::models::{
    AnalysisReport, BugFinding, EngineResult, ImprovementItem, RuntimeMemoryBudget, Severity,
};

#[derive(Clone, Copy)]
struct AnalysisScope {
    upid: Option<i64>,
    ts_start: Option<i64>,
    ts_end: Option<i64>,
    warning_rss_bytes: u64,
}

impl AnalysisScope {
    fn slice_filter(&self, alias: &str) -> String {
        let mut conds = Vec::new();
        if let Some(u) = self.upid {
            conds.push(format!("{alias}.upid = {u}"));
        }
        if let Some(t0) = self.ts_start {
            conds.push(format!("({alias}.ts + {alias}.dur) >= {t0}"));
        }
        if let Some(t1) = self.ts_end {
            conds.push(format!("{alias}.ts <= {t1}"));
        }
        conds.join(" AND ")
    }

    fn simple_filter(&self, ts_col: &str, upid_col: &str) -> String {
        let mut conds = Vec::new();
        if let Some(u) = self.upid {
            conds.push(format!("{upid_col} = {u}"));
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
    let scope = AnalysisScope {
        upid: target_upid,
        ts_start,
        ts_end,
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

    let results: Vec<EngineResult<Vec<BugFinding>>> = detectors
        .par_iter()
        .map(|detector| {
            let conn = open_readonly_at(db_path, budget, start_ts_ns, end_ts_ns)?;
            detector(&conn, scope)
        })
        .collect();

    let mut findings: Vec<BugFinding> = Vec::new();
    for res in results {
        match res {
            Ok(mut batch) => findings.append(&mut batch),
            Err(err) => {
                log::warn!("Bug detector warning: {err}");
            }
        }
    }

    // Sort highest severity first, then longest duration.
    findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| b.dur_ns.cmp(&a.dur_ns))
    });

    // Assign stable sequential IDs after parallel merge.
    for (i, f) in findings.iter_mut().enumerate() {
        f.id = format!("PTB-{:04}", i + 1);
    }

    let mut critical_count = 0usize;
    let mut high_count = 0usize;
    let mut medium_count = 0usize;
    let mut low_count = 0usize;
    let mut penalty_sum = 0i32;

    for f in &findings {
        match f.severity {
            Severity::Critical => critical_count += 1,
            Severity::High => high_count += 1,
            Severity::Medium => medium_count += 1,
            Severity::Low => low_count += 1,
        }
    }
    // Cap penalty per severity tier so one noisy category doesn't mask everything equally.
    penalty_sum += (critical_count.min(4) as i32) * Severity::Critical.penalty();
    penalty_sum += (high_count.min(6) as i32) * Severity::High.penalty();
    penalty_sum += (medium_count.min(8) as i32) * Severity::Medium.penalty();
    penalty_sum += (low_count.min(10) as i32) * Severity::Low.penalty();
    let health_score = (100 - penalty_sum).clamp(0, 100) as u8;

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
    })
}

fn build_top_improvements(findings: &[BugFinding]) -> Vec<ImprovementItem> {
    let mut map: AHashMap<String, (Severity, usize, f64, String, String)> = AHashMap::new();
    for f in findings {
        let entry = map.entry(f.category.clone()).or_insert_with(|| {
            (
                f.severity,
                0,
                0.0,
                f.title.clone(),
                f.improvement_action.clone(),
            )
        });
        if f.severity > entry.0 {
            entry.0 = f.severity;
            entry.3 = f.title.clone();
            entry.4 = f.improvement_action.clone();
        }
        entry.1 += 1;
        entry.2 += (f.dur_ns.max(0) as f64) / 1_000_000.0;
    }

    let mut items: Vec<ImprovementItem> = map
        .into_iter()
        .map(|(category, (priority, count, impact_ms, title, action))| ImprovementItem {
            rank: 0,
            category,
            priority,
            title,
            finding_count: count,
            total_impact_ms: impact_ms,
            action,
        })
        .collect();

    items.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.total_impact_ms.total_cmp(&a.total_impact_ms))
            .then_with(|| b.finding_count.cmp(&a.finding_count))
    });
    items.truncate(10);
    for (i, item) in items.iter_mut().enumerate() {
        item.rank = (i + 1) as u32;
    }
    items
}

/// 1. ANRs & Main-Thread Stalls (8.3ms / 16.6ms / 100ms / 500ms / 5000ms) with wait attribution.
fn detect_anrs_and_main_thread_stalls(
    conn: &Connection,
    scope: AnalysisScope,
) -> EngineResult<Vec<BugFinding>> {
    let mut out = Vec::new();
    let f = scope.slice_filter("ts");
    let extra = if f.is_empty() {
        String::new()
    } else {
        format!("AND {}", f.replace("ts.upid", "t.upid"))
    };

    let sql = format!(
        "SELECT ts.ts, ts.dur, ts.state, ts.io_wait, t.name, t.tid, t.utid, p.name
         FROM thread_state ts
         JOIN thread t ON t.utid = ts.utid
         LEFT JOIN process p ON p.upid = t.upid
         WHERE t.is_main_thread = 1 AND ts.state != 'Running' AND ts.dur >= 8300000 {extra}
         ORDER BY ts.dur DESC LIMIT 60"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let dur: i64 = r.get(1)?;
        let state: String = r.get(2)?;
        let io_wait: i32 = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let pkg: String = r.get::<_, Option<String>>(7)?.unwrap_or_default();
        let ms = dur as f64 / 1_000_000.0;

        let severity = if dur >= 5_000_000_000 {
            Severity::Critical
        } else if dur >= 500_000_000 {
            Severity::Critical
        } else if dur >= 100_000_000 {
            Severity::High
        } else if dur >= 16_600_000 {
            Severity::Medium
        } else {
            Severity::Low
        };

        let cause_label = if io_wait == 1 || state == "D" {
            "D-state Uninterruptible I/O"
        } else if state == "R" {
            "Runnable CPU Starvation"
        } else {
            "Sleeping / Waiting on Lock or MessageQueue"
        };

        let title = if dur >= 5_000_000_000 {
            format!("ANR Risk: UI thread blocked {ms:.1} ms ({cause_label})")
        } else if dur >= 100_000_000 {
            format!("Visible Freeze: UI stall {ms:.1} ms ({cause_label})")
        } else if dur >= 16_600_000 {
            format!("60 Hz Frame Drop Risk: UI blocked {ms:.1} ms")
        } else {
            format!("120 Hz Budget Miss: UI stalled {ms:.1} ms")
        };

        out.push(BugFinding {
            id: String::new(),
            severity,
            category: String::from("ANR & Main-Thread Stalls"),
            title,
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: None,
            evidence_summary: format!("Process '{pkg}' main thread stayed in '{state}' (io_wait={io_wait}) for {ms:.2} ms."),
            root_cause: cause_label.to_string(),
            improvement_action: match cause_label {
                "D-state Uninterruptible I/O" => "Move file, SQLite, SharedPreferences/DataStore, and asset reads off Dispatchers.Main onto Dispatchers.IO.".into(),
                "Runnable CPU Starvation" => "Lower background thread priorities (Process.THREAD_PRIORITY_BACKGROUND) and avoid saturating cores during UI frames.".into(),
                _ => "Inspect overlapping ART monitor locks, Binder calls, or blocking coroutines on the main thread; switch to non-blocking suspending flows.".into(),
            },
        });
    }

    // Also catch long Choreographer#doFrame / MessageQueue stalls directly from slices.
    let sf = scope.slice_filter("s");
    let sf_extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let slice_sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0)
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE (s.name LIKE '%Choreographer#doFrame%' OR s.name LIKE '%monitor contention%' OR s.name LIKE '%MessageQueue%')
           AND s.dur >= 16600000 {sf_extra}
         ORDER BY s.dur DESC LIMIT 40"
    );
    let mut sstmt = conn.prepare(&slice_sql)?;
    let mut srows = sstmt.query([])?;
    while let Some(r) = srows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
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
    let ff = scope.simple_filter("ts", "upid");
    let ff_extra = if ff.is_empty() { String::new() } else { format!("AND {ff}") };
    let fsql = format!(
        "SELECT ts, dur, layer_name, jank_label, present_type, pid, gpu_composition
         FROM frame_timeline
         WHERE is_expected = 0 AND jank_type != 0 {ff_extra}
         ORDER BY dur DESC LIMIT 50"
    );
    let mut stmt = conn.prepare(&fsql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let dur: i64 = r.get(1)?;
        let layer: String = r.get(2)?;
        let jank: String = r.get(3)?;
        let ptype: String = r.get(4)?;
        let pid: i32 = r.get(5)?;
        let gpu_comp: i32 = r.get(6)?;
        let ms = dur as f64 / 1_000_000.0;
        let sev = if jank.contains("AppDeadlineMissed") && dur >= 33_000_000 {
            Severity::High
        } else if jank.contains("BufferStuffing") || jank.contains("SfGpuDeadlineMissed") {
            Severity::Medium
        } else {
            Severity::Low
        };
        out.push(BugFinding {
            id: String::new(),
            severity: sev,
            category: String::from("Frame Jank & Rendering"),
            title: format!("Janky frame [{jank}] on '{layer}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: String::from("RenderThread/SF"),
            tid: pid,
            slice_id: None,
            evidence_summary: format!("present_type={ptype}, jank={jank}, gpu_composition={gpu_comp}, duration={ms:.2} ms."),
            root_cause: format!("Frame missed target vsync deadline due to {jank}."),
            improvement_action: "Optimize Measure/Layout/Draw work, avoid unnecessary GPU readbacks/overdraw, and keep UI+RenderThread total < 8.3 ms (120 Hz) or < 16.6 ms (60 Hz).".into(),
        });
    }

    // Compose Recomposition, measure/layout, RenderThread DrawFrame, eglSwapBuffers, ANGLE overhead.
    let sf = scope.slice_filter("s");
    let sf_extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0)
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE (
            s.name LIKE '%Recompose%'
            OR s.name LIKE '%Compose:recompose%'
            OR s.name LIKE '%AndroidOwner:measureAndLayout%'
            OR s.name LIKE '%DrawFrame%'
            OR s.name LIKE '%syncFrameState%'
            OR s.name LIKE '%dequeueBuffer%'
            OR s.name LIKE '%eglSwapBuffers%'
            OR s.name LIKE '%ANGLE%'
            OR s.name LIKE '%rx::%'
         ) AND s.dur >= 4000000 {sf_extra}
         ORDER BY s.dur DESC LIMIT 60"
    );
    let mut sstmt = conn.prepare(&sql)?;
    let mut srows = sstmt.query([])?;
    while let Some(r) = srows.next()? {
        let sid: i64 = r.get(0)?;
        let ts: i64 = r.get(1)?;
        let dur: i64 = r.get(2)?;
        let name: String = r.get(3)?;
        let tname: String = r.get(4)?;
        let tid: i32 = r.get(5)?;
        let ms = dur as f64 / 1_000_000.0;
        let is_angle = name.contains("ANGLE") || name.contains("rx::");
        let is_compose = name.contains("Recompose") || name.contains("Compose:");
        let sev = if ms >= 24.0 {
            Severity::High
        } else if ms >= 10.0 {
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
        out.push(BugFinding {
            id: String::new(),
            severity: sev,
            category: String::from("Frame Jank & Rendering"),
            title: format!("Slow render slice '{name}' ({ms:.1} ms)"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: Some(sid),
            evidence_summary,
            root_cause: cause.into(),
            improvement_action: action.into(),
        });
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
                COALESCE(sp.name, 'pid_' || b.server_pid)
         FROM binder_txns b
         JOIN thread t ON t.utid = b.client_utid
         LEFT JOIN process sp ON sp.pid = b.server_pid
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
            evidence_summary: format!("Sync transaction {iface} -> server '{sname}' (pid {spid}) blocked UI thread for {ms:.2} ms."),
            root_cause: "Synchronous cross-process Binder IPC executed on main UI thread.".into(),
            improvement_action: "Cache repeated system service queries, move Binder calls onto a background dispatcher, or switch to async oneway callbacks.".into(),
        });
    }

    // Binder floods: > 100 calls per process in trace slice window.
    let f_extra = if bf.is_empty() { String::new() } else { format!("AND {bf}") };
    let flood_sql = format!(
        "SELECT b.client_upid, COALESCE(p.name, ''), COUNT(*) AS cnt, MIN(b.ts), MAX(b.ts)
         FROM binder_txns b
         LEFT JOIN process p ON p.upid = b.client_upid
         WHERE b.is_reply = 0 {f_extra}
         GROUP BY b.client_upid
         HAVING cnt >= 150
         ORDER BY cnt DESC LIMIT 10"
    );
    let mut fstmt = conn.prepare(&flood_sql)?;
    let mut frows = fstmt.query([])?;
    while let Some(r) = frows.next()? {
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
                evidence_summary: format!("{cnt} outgoing Binder transactions over {span_s:.2} s ({rate:.1} tx/s)."),
                root_cause: "Unbatched chatty IPC calls triggering kernel binder overhead and Android 17 anomaly risk.".into(),
                improvement_action: "Batch IPC requests, memoize immutable IPC metadata, and debounce rapid state broadcasts.".into(),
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
    let sf = scope.slice_filter("s");
    let extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };

    let sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0), COALESCE(t.is_main_thread, 0)
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE (
            s.name LIKE '%SQLite%'
            OR s.name LIKE '%SharedPreferences%'
            OR s.name LIKE '%fs_read%'
            OR s.name LIKE '%fs_write%'
            OR s.name LIKE '%fsync%'
            OR s.name LIKE '%mutex%'
            OR s.name LIKE '%lock%'
         ) AND (t.is_main_thread = 1 OR t.name LIKE '%RenderThread%')
           AND s.dur >= 2000000 {extra}
         ORDER BY s.dur DESC LIMIT 50"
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
        let ms = dur as f64 / 1_000_000.0;
        let is_io = name.contains("SQLite") || name.contains("SharedPreferences") || name.contains("fs_");
        out.push(BugFinding {
            id: String::new(),
            severity: if ms >= 50.0 { Severity::High } else { Severity::Medium },
            category: String::from("Disk I/O & Lock Contention"),
            title: format!("Blocking {} on {tname}: '{name}' ({ms:.1} ms)", if is_io { "I/O" } else { "lock" }),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: Some(sid),
            evidence_summary: format!("Slice '{name}' executed on latency-critical thread for {ms:.2} ms."),
            root_cause: if is_io {
                "Synchronous disk/database/preferences access on UI or RenderThread.".into()
            } else {
                "Lock contention stalled latency-critical UI or RenderThread.".into()
            },
            improvement_action: if is_io {
                "Move SQLite/file I/O to Dispatchers.IO, enable WAL mode, and replace SharedPreferences commit()/reads with async DataStore.".into()
            } else {
                "Shorten critical sections and avoid holding mutexes across I/O, allocations, or callbacks.".into()
            },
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
        "SELECT tr.id, tr.name, tr.upid, COALESCE(p.name, ''),
                MIN(c.value), MAX(c.value), MIN(c.ts), MAX(c.ts), COUNT(*)
         FROM counter c
         JOIN track tr ON tr.id = c.track_id
         LEFT JOIN process p ON p.upid = tr.upid
         WHERE (tr.name LIKE 'mem.rss%' OR tr.name LIKE '%Heap%') {uf}
         GROUP BY tr.id
         HAVING COUNT(*) >= 3"
    );
    let mut stmt = conn.prepare(&msql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let metric: String = r.get(1)?;
        let pkg: String = r.get(3)?;
        let min_v: f64 = r.get(4)?;
        let max_v: f64 = r.get(5)?;
        let t0: i64 = r.get(6)?;
        let t1: i64 = r.get(7)?;
        let delta_mb = (max_v - min_v) / (1024.0 * 1024.0);
        let max_mb = max_v / (1024.0 * 1024.0);

        if delta_mb >= 24.0 {
            out.push(BugFinding {
                id: String::new(),
                severity: if delta_mb >= 100.0 { Severity::Critical } else { Severity::High },
                category: String::from("Memory Leaks & GC Pressure"),
                title: format!("Sustained {metric} growth in '{pkg}' (+{delta_mb:.1} MB)"),
                ts_ns: t0,
                dur_ns: (t1 - t0).max(0),
                thread_name: pkg.clone(),
                tid: 0,
                slice_id: None,
                evidence_summary: format!("{metric} climbed from {:.1} MB to {max_mb:.1} MB (+{delta_mb:.1} MB) without reclamation.", min_v / (1024.0 * 1024.0)),
                root_cause: "Possible retained reference leak, unbounded cache, or large bitmap/buffer allocation without eviction.".into(),
                improvement_action: "Capture a heap graph, inspect dominator classes, release bitmaps/listeners in Lifecycle onStop/onDestroy, and bound LRU caches.".into(),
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
                thread_name: pkg,
                tid: 0,
                slice_id: None,
                evidence_summary: format!(
                    "Peak {metric} ({max_mb:.0} MB) approaches device safe threshold ({:.0} MB).",
                    scope.warning_rss_bytes as f64 / (1024.0 * 1024.0)
                ),
                root_cause: "High resident memory footprint risks lmkd kill or Android 17 memory-limit enforcement.".into(),
                improvement_action: "Implement ComponentCallbacks2.onTrimMemory flushing, call madvise(MADV_DONTNEED) on mmap caches, and shrink SQLite page cache on backgrounding.".into(),
            });
        }
    }

    // ART GC pauses
    let sf = scope.slice_filter("s");
    let sf_extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let gc_sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0)
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE (s.name LIKE '%GC%' OR s.name LIKE '%HeapTaskDaemon%' OR s.name LIKE '%ConcurrentCopying%')
           AND s.dur >= 10000000 {sf_extra}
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
            evidence_summary: format!("GC slice '{name}' ran for {ms:.2} ms."),
            root_cause: "High allocation rate triggering garbage collection cycles during active execution.".into(),
            improvement_action: "Reuse objects/buffers in hot loops, eliminate boxing/temporary String allocations per frame, and verify R8 optimizes dead wrappers.".into(),
        });
    }

    // Top retained ART Heap dominator classes if heap graph is present.
    let h_extra = match scope.upid {
        Some(u) => format!("WHERE upid = {u}"),
        None => String::new(),
    };
    let hsql = format!(
        "SELECT class_name, COUNT(*) AS objs, SUM(self_size) AS total_bytes
         FROM heap_graph_object
         {h_extra}
         GROUP BY class_name
         HAVING total_bytes >= 1048576
         ORDER BY total_bytes DESC LIMIT 10"
    );
    let mut hstmt = conn.prepare(&hsql)?;
    let mut hrows = hstmt.query([])?;
    while let Some(r) = hrows.next()? {
        let cname: String = r.get(0)?;
        let objs: i64 = r.get(1)?;
        let bytes: i64 = r.get(2)?;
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
            evidence_summary: format!("{objs} live instances retaining {mb:.2} MB self size."),
            root_cause: "Dominant class occupying significant heap budget.".into(),
            improvement_action: "Inspect shortest GC root path in Flamegraph (heap_dominator mode) and ensure static/singleton caches drop unused references.".into(),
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
    let sf = scope.slice_filter("s");
    let extra = if sf.is_empty() { String::new() } else { format!("AND {sf}") };
    let sql = format!(
        "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, ''), COALESCE(t.tid, 0)
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE (
            s.name LIKE '%bindApplication%'
            OR s.name LIKE '%ContentProvider%'
            OR s.name LIKE '%activityStart%'
            OR s.name LIKE '%activityResume%'
            OR s.name LIKE '%inflate%'
            OR s.name LIKE '%ClassInit%'
            OR s.name LIKE '%VerifyClass%'
            OR s.name LIKE '%JIT compiling%'
         ) AND s.dur >= 15000000 {extra}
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
    let lf = scope.simple_filter("ts", "upid");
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
        "SELECT ts, tid, tag, msg FROM android_logs {extra} ORDER BY ts ASC LIMIT 20000"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut tag_buckets: AHashMap<(String, i64), (usize, i64, i32)> = AHashMap::new();
    let mut matched_hits = 0usize;

    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let tid: i32 = r.get(1)?;
        let tag: String = r.get(2)?;
        let msg: String = r.get(3)?;

        let sec_bucket = ts / 1_000_000_000;
        let b = tag_buckets.entry((tag.clone(), sec_bucket)).or_insert((0, ts, tid));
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
                        evidence_summary: msg.chars().take(240).collect(),
                        root_cause: format!("Embedded logcat matched '{needle}'."),
                        improvement_action: action.into(),
                    });
                    break;
                }
            }
        }
    }

    for ((tag, _sec), (cnt, ts, tid)) in tag_buckets {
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
                evidence_summary: format!("Tag emitted {cnt} log entries in a single second (threshold: 50 msg/s)."),
                root_cause: "Excessive logging inside a hot frame/network/sensor loop causing CPU & allocation churn.".into(),
                improvement_action: "Rate-limit or strip verbose/debug log calls in release builds via R8 `-assumenosideeffects`.".into(),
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
    let tf = scope.slice_filter("ts");
    let extra = if tf.is_empty() {
        String::new()
    } else {
        format!("AND {}", tf.replace("ts.upid", "t.upid"))
    };

    // Long Runnable delays indicating CPU saturation / starvation.
    let rsql = format!(
        "SELECT ts.ts, ts.dur, t.name, t.tid
         FROM thread_state ts
         JOIN thread t ON t.utid = ts.utid
         WHERE ts.state = 'R' AND ts.dur >= 10000000 {extra}
         ORDER BY ts.dur DESC LIMIT 25"
    );
    let mut stmt = conn.prepare(&rsql)?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let ts: i64 = r.get(0)?;
        let dur: i64 = r.get(1)?;
        let tname: String = r.get(2)?;
        let tid: i32 = r.get(3)?;
        let ms = dur as f64 / 1_000_000.0;
        out.push(BugFinding {
            id: String::new(),
            severity: if ms >= 50.0 { Severity::High } else { Severity::Medium },
            category: String::from("CPU, Thermal & Threading"),
            title: format!("CPU starvation: '{tname}' runnable wait {ms:.1} ms"),
            ts_ns: ts,
            dur_ns: dur,
            thread_name: tname,
            tid,
            slice_id: None,
            evidence_summary: format!("Thread stayed runnable (waiting for a CPU core) for {ms:.2} ms."),
            root_cause: "All eligible CPU cores saturated or thermal throttling reduced capacity.".into(),
            improvement_action: "Bound thread pool concurrency to Runtime.availableProcessors(), avoid busy loops, and adopt ADPF performance hint sessions.".into(),
        });
    }

    // CPU frequency drop check (potential thermal throttling).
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
            evidence_summary: format!("Frequency ranged from {min_f:.0} kHz to {max_f:.0} kHz."),
            root_cause: "Possible DVFS idle scaling or thermal throttling during sustained load.".into(),
            improvement_action: "Monitor AThermalManager headroom and shed background rendering/analysis work when thermal headroom tightens.".into(),
        });
    }

    // Excessive thread churn detection.
    let thr_extra = match scope.upid {
        Some(u) => format!("WHERE p.upid = {u}"),
        None => String::new(),
    };
    let churn_sql = format!(
        "SELECT p.name, COUNT(t.utid) AS tcnt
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
        let pkg: String = r.get(0)?;
        let tcnt: i64 = r.get(1)?;
        out.push(BugFinding {
            id: String::new(),
            severity: if tcnt >= 200 { Severity::High } else { Severity::Medium },
            category: String::from("CPU, Thermal & Threading"),
            title: format!("High thread count in '{pkg}' ({tcnt} threads)"),
            ts_ns: 0,
            dur_ns: 0,
            thread_name: pkg,
            tid: 0,
            slice_id: None,
            evidence_summary: format!("Process spawned {tcnt} unique threads during the trace."),
            root_cause: "Unbounded executor/thread creation increasing scheduler overhead and stack memory.".into(),
            improvement_action: "Share structured Kotlin Coroutine dispatchers or bounded rayon/tokio pools instead of spawning raw threads.".into(),
        });
    }

    let _ = params![];
    Ok(out)
}
