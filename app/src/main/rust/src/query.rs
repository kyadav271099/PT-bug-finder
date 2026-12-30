//! PerfettoSQL query runner, built-in presets, and Pivot Table aggregation engine.

use std::time::Instant;

use ahash::AHashMap;
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection};

use crate::models::{EngineError, EngineResult, PivotRequest, PivotRow, QueryResult};

pub const MAX_QUERY_ROWS: usize = 5000;

/// Named built-in PerfettoSQL presets matching `ui.perfetto.dev` + Android 17 checks.
pub fn preset_sql(name: &str) -> Option<&'static str> {
    match name {
        "android_startups" => Some(
            "SELECT p.name AS package, t.name AS thread, s.name AS stage,
                    ROUND(DUR_MS(s.dur), 2) AS dur_ms, ROUND(TS_REL_MS(s.ts), 2) AS start_ms
             FROM slice s
             LEFT JOIN thread t ON t.utid = s.utid
             LEFT JOIN process p ON p.upid = s.upid
             WHERE s.name LIKE '%bindApplication%'
                OR s.name LIKE '%activityStart%'
                OR s.name LIKE '%activityResume%'
                OR s.name LIKE '%ContentProvider%'
                OR s.name LIKE '%inflate%'
                OR s.name LIKE '%ClassInit%'
                OR s.name LIKE '%VerifyClass%'
             ORDER BY s.dur DESC LIMIT 200",
        ),
        "android_jank_summary" => Some(
            "SELECT p.name AS package, f.layer_name, f.jank_label, f.present_type,
                    COUNT(*) AS frame_count,
                    ROUND(AVG(DUR_MS(f.dur)), 2) AS avg_ms,
                    ROUND(MAX(DUR_MS(f.dur)), 2) AS max_ms
             FROM frame_timeline f
             LEFT JOIN process p ON p.upid = f.upid
             WHERE f.is_expected = 0 AND f.jank_type != 0
             GROUP BY p.name, f.layer_name, f.jank_label, f.present_type
             ORDER BY frame_count DESC LIMIT 100",
        ),
        "android_binder_main_thread" => Some(
            "SELECT p.name AS client_pkg, t.name AS client_thread, b.server_pid, b.interface_name,
                    ROUND(DUR_MS(b.dur), 2) AS dur_ms, ROUND(TS_REL_MS(b.ts), 2) AS start_ms
             FROM binder_txns b
             JOIN thread t ON t.utid = b.client_utid
             JOIN process p ON p.upid = b.client_upid
             WHERE t.is_main_thread = 1 AND b.is_reply = 0 AND b.dur >= 4000000
             ORDER BY b.dur DESC LIMIT 200",
        ),
        "android_anr_suspects" => Some(
            "SELECT p.name AS package, t.name AS thread, ts.state, ts.io_wait,
                    ROUND(DUR_MS(ts.dur), 2) AS dur_ms, ROUND(TS_REL_MS(ts.ts), 2) AS start_ms
             FROM thread_state ts
             JOIN thread t ON t.utid = ts.utid
             JOIN process p ON p.upid = t.upid
             WHERE t.is_main_thread = 1 AND ts.state != 'Running' AND ts.dur >= 100000000
             ORDER BY ts.dur DESC LIMIT 200",
        ),
        "android_memory_leak_check" => Some(
            "SELECT p.name AS package, tr.name AS metric,
                    ROUND(MIN(c.value) / 1048576.0, 2) AS min_mb,
                    ROUND(MAX(c.value) / 1048576.0, 2) AS max_mb,
                    ROUND((MAX(c.value) - MIN(c.value)) / 1048576.0, 2) AS delta_mb
             FROM counter c
             JOIN track tr ON tr.id = c.track_id
             LEFT JOIN process p ON p.upid = tr.upid
             WHERE tr.name LIKE 'mem.%' OR tr.name LIKE '%Heap%'
             GROUP BY p.name, tr.name
             HAVING delta_mb > 4.0
             ORDER BY delta_mb DESC LIMIT 100",
        ),
        "android_top_slices" => Some(
            "SELECT s.name, s.category, COUNT(*) AS calls,
                    ROUND(SUM(DUR_MS(s.dur)), 2) AS total_ms,
                    ROUND(AVG(DUR_MS(s.dur)), 2) AS avg_ms,
                    ROUND(MAX(DUR_MS(s.dur)), 2) AS max_ms,
                    ROUND(SUM(DUR_MS(s.self_dur)), 2) AS self_ms
             FROM slice s
             GROUP BY s.name, s.category
             ORDER BY total_ms DESC LIMIT 150",
        ),
        "cpu_per_thread" => Some(
            "SELECT p.name AS package, t.name AS thread, t.tid,
                    COUNT(*) AS slices_run,
                    ROUND(SUM(DUR_MS(sc.dur)), 2) AS cpu_ms
             FROM sched sc
             JOIN thread t ON t.utid = sc.utid
             JOIN process p ON p.upid = t.upid
             GROUP BY sc.utid
             ORDER BY cpu_ms DESC LIMIT 150",
        ),
        "android_17_app_readiness" => Some(
            "SELECT p.name AS package,
                    SUM(CASE WHEN l.msg LIKE '%KeyStoreException%' THEN 1 ELSE 0 END) AS keystore_errors,
                    SUM(CASE WHEN l.msg LIKE '%FileUriExposed%' OR l.msg LIKE '%SecurityException%' THEN 1 ELSE 0 END) AS uri_or_sec_errors,
                    SUM(CASE WHEN l.msg LIKE '%ACCESS_LOCAL_NETWORK%' THEN 1 ELSE 0 END) AS local_net_warnings,
                    SUM(CASE WHEN l.msg LIKE '%StrictMode%' THEN 1 ELSE 0 END) AS strictmode_hits,
                    SUM(CASE WHEN l.msg LIKE '%ANGLE%' OR l.msg LIKE '%OpenGL%' THEN 1 ELSE 0 END) AS gles_angle_logs
             FROM android_logs l
             LEFT JOIN process p ON p.upid = l.upid
             GROUP BY p.name
             HAVING (keystore_errors + uri_or_sec_errors + local_net_warnings + strictmode_hits + gles_angle_logs) > 0
             ORDER BY (keystore_errors + uri_or_sec_errors + strictmode_hits) DESC",
        ),
        _ => None,
    }
}

/// Execute a read-only PerfettoSQL query safely with row cap and timing telemetry.
pub fn run_sql(conn: &Connection, sql: &str, max_rows: usize) -> EngineResult<QueryResult> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(EngineError::InvalidQuery("SQL query is empty".into()));
    }
    let upper = trimmed.to_ascii_uppercase();
    // Enforce read-only SQL interface from user prompt/editor to prevent corrupting trace DB.
    if upper.starts_with("DROP ")
        || upper.starts_with("DELETE ")
        || upper.starts_with("TRUNCATE ")
        || upper.starts_with("ALTER ")
        || upper.starts_with("ATTACH ")
        || upper.starts_with("DETACH ")
    {
        return Err(EngineError::InvalidQuery(
            "Destructive SQL statements are disabled on trace databases".into(),
        ));
    }

    let limit = max_rows.clamp(1, MAX_QUERY_ROWS);
    let started = Instant::now();
    let mut stmt = conn.prepare(trimmed)?;
    let col_count = stmt.column_count();
    let columns: Vec<String> = (0..col_count)
        .map(|i| stmt.column_name(i).unwrap_or("col").to_string())
        .collect();

    let mut rows_out: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut query_rows = stmt.query([])?;

    while let Some(row) = query_rows.next()? {
        if rows_out.len() >= limit {
            truncated = true;
            break;
        }
        let mut r = Vec::with_capacity(col_count);
        for c in 0..col_count {
            let cell = match row.get_ref(c)? {
                ValueRef::Null => String::new(),
                ValueRef::Integer(i) => i.to_string(),
                ValueRef::Real(f) => {
                    if (f.fract()).abs() < 1e-9 && f.abs() < 1e15 {
                        format!("{f:.0}")
                    } else {
                        format!("{f:.3}")
                    }
                }
                ValueRef::Text(b) => std::str::from_utf8(b).unwrap_or("<utf8>").to_string(),
                ValueRef::Blob(b) => format!("<blob {}B>", b.len()),
            };
            r.push(cell);
        }
        rows_out.push(r);
    }

    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let row_count = rows_out.len();
    Ok(QueryResult {
        columns,
        rows: rows_out,
        elapsed_ms,
        truncated,
        row_count,
    })
}

/// Full Pivot Table aggregator matching `ui.perfetto.dev` group/area-selection stats.
pub fn compute_pivot(conn: &Connection, req: &PivotRequest) -> EngineResult<Vec<PivotRow>> {
    let group_expr = match req.group_by.as_str() {
        "process" => "COALESCE(p.name, 'unknown')",
        "thread" => "COALESCE(t.name, 'unknown')",
        "category" => "COALESCE(s.category, '')",
        "state" => {
            return compute_thread_state_pivot(conn, req);
        }
        _ => "COALESCE(s.name, '')",
    };

    let mut conditions = Vec::new();
    if let (Some(ts0), Some(ts1)) = (req.ts_start, req.ts_end) {
        let max_dur = crate::db::query_max_slice_dur(conn);
        let lookback = ts0.saturating_sub(max_dur);
        conditions.push(format!(
            "s.ts >= {lookback} AND s.ts <= {ts1} AND (s.ts + s.dur) >= {ts0}"
        ));
    }
    if let Some(upid) = req.upid {
        conditions.push(format!("s.upid = {upid}"));
    }
    if !req.track_ids.is_empty() {
        let joined = req
            .track_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        conditions.push(format!("s.track_id IN ({joined})"));
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };

    let sql = format!(
        "SELECT {group_expr} AS gkey, s.dur, s.self_dur
         FROM slice s
         LEFT JOIN process p ON p.upid = s.upid
         LEFT JOIN thread t ON t.utid = s.utid
         {where_clause}"
    );

    aggregate_pivot_sql(conn, &sql, &req.sort_by, req.limit.clamp(1, 500))
}

fn compute_thread_state_pivot(conn: &Connection, req: &PivotRequest) -> EngineResult<Vec<PivotRow>> {
    let mut conds = Vec::new();
    if let Some(ts0) = req.ts_start {
        conds.push(format!("(ts.ts + ts.dur) >= {ts0}"));
    }
    if let Some(ts1) = req.ts_end {
        conds.push(format!("ts.ts <= {ts1}"));
    }
    if let Some(upid) = req.upid {
        conds.push(format!("t.upid = {upid}"));
    }
    let where_clause = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let sql = format!(
        "SELECT ts.state AS gkey, ts.dur, ts.dur
         FROM thread_state ts
         LEFT JOIN thread t ON t.utid = ts.utid
         {where_clause}"
    );
    aggregate_pivot_sql(conn, &sql, &req.sort_by, req.limit.clamp(1, 500))
}

fn aggregate_pivot_sql(
    conn: &Connection,
    sql: &str,
    sort_by: &str,
    limit: usize,
) -> EngineResult<Vec<PivotRow>> {
    let mut stmt = conn.prepare(sql)?;
    struct Accum {
        durations: Vec<i64>,
        sum_dur: i64,
        sum_self: i64,
        max_dur: i64,
    }
    let mut groups: AHashMap<String, Accum> = AHashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key: String = r.get::<_, Option<String>>(0)?.unwrap_or_default();
        let dur: i64 = r.get(1)?;
        let self_dur: i64 = r.get(2)?;
        let entry = groups.entry(key).or_insert_with(|| Accum {
            durations: Vec::new(),
            sum_dur: 0,
            sum_self: 0,
            max_dur: 0,
        });
        entry.sum_dur = entry.sum_dur.saturating_add(dur);
        entry.sum_self = entry.sum_self.saturating_add(self_dur);
        if dur > entry.max_dur {
            entry.max_dur = dur;
        }
        // Bound per-group sample storage for p95 on huge traces.
        if entry.durations.len() < 4000 {
            entry.durations.push(dur);
        }
    }

    let mut result: Vec<PivotRow> = groups
        .into_iter()
        .map(|(group_key, mut acc)| {
            let count = acc.durations.len() as i64;
            let avg_ns = if count > 0 { acc.sum_dur as f64 / count as f64 } else { 0.0 };
            acc.durations.sort_unstable();
            let p95_ns = if acc.durations.is_empty() {
                0
            } else {
                let idx = ((acc.durations.len() - 1) as f64 * 0.95).round() as usize;
                acc.durations[idx.min(acc.durations.len() - 1)]
            };
            PivotRow {
                group_key,
                count,
                sum_dur_ms: acc.sum_dur as f64 / 1_000_000.0,
                avg_dur_ms: avg_ns / 1_000_000.0,
                max_dur_ms: acc.max_dur as f64 / 1_000_000.0,
                p95_dur_ms: p95_ns as f64 / 1_000_000.0,
                self_time_ms: acc.sum_self as f64 / 1_000_000.0,
            }
        })
        .collect();

    result.sort_by(|a, b| match sort_by {
        "count" => b.count.cmp(&a.count),
        "avg" => b.avg_dur_ms.total_cmp(&a.avg_dur_ms),
        "max" => b.max_dur_ms.total_cmp(&a.max_dur_ms),
        "p95" => b.p95_dur_ms.total_cmp(&a.p95_dur_ms),
        "self" => b.self_time_ms.total_cmp(&a.self_time_ms),
        _ => b.sum_dur_ms.total_cmp(&a.sum_dur_ms),
    });
    result.truncate(limit);
    Ok(result)
}

/// Lists all available preset names for Kotlin UI chips.
pub fn list_presets() -> Vec<(&'static str, &'static str)> {
    vec![
        ("android_startups", "App Startup Stages"),
        ("android_jank_summary", "Frame Jank Summary"),
        ("android_binder_main_thread", "Main-Thread Binder IPC"),
        ("android_anr_suspects", "ANR Suspects (>100ms)"),
        ("android_memory_leak_check", "Memory Growth / Leaks"),
        ("android_top_slices", "Top Expensive Slices"),
        ("cpu_per_thread", "CPU Time per Thread"),
        ("android_17_app_readiness", "Android 17 Readiness"),
    ]
}

/// Quick helper to list traced processes ordered by slice activity.
pub fn list_processes(conn: &Connection) -> EngineResult<Vec<(i64, i32, String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT p.upid, p.pid, p.name, COUNT(s.id) AS slice_cnt
         FROM process p
         LEFT JOIN slice s ON s.upid = p.upid
         GROUP BY p.upid
         ORDER BY slice_cnt DESC, p.pid ASC
         LIMIT 200",
    )?;
    let mut out = Vec::new();
    let mut rows = stmt.query(params![])?;
    while let Some(r) = rows.next()? {
        out.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
    }
    Ok(out)
}
