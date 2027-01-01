//! High-throughput bulk SQLite PerfettoSQL storage engine with covering B-Tree
//! indexing, cluster-anchored trace bounds, counter coalescing, synthetic unmapped
//! process handling (upid = 0), Android App Package resolution, and bounded 16 MiB cache.

use std::path::{Path, PathBuf};

use ahash::{AHashMap, AHashSet};
use rusqlite::functions::FunctionFlags;
use rusqlite::{params, Connection};

use crate::models::{
    clean_proto_str, decode_jank_type_label, extract_package_from_cmdline,
    extract_package_from_layer, is_android_package_name, is_effective_frame_jank,
    is_non_animating_only, is_real_jank_type,
    purge_allocator_pages, AndroidLogRecord, ArgRecord, BinderTxnRecord, CallstackSampleRecord,
    CounterRecord, EngineResult, FlowRecord, FrameTimelineRecord, HeapGraphObjectRecord,
    HeapGraphReferenceRecord, PackageRecord, ProcessOverviewItem, ProcessRecord,
    RuntimeMemoryBudget, SchedRecord, SliceRecord, StringArena, ThreadRecord, ThreadStateRecord,
    TraceFormat, TraceSummary, MAX_SLICE_LOOKBACK_CAP_NS, MIN_VALID_TRACE_TS_NS,
    THREAD_NAME_PRIO_MAIN_FALLBACK, THREAD_NAME_PRIO_SCHED_SWITCH, THREAD_NAME_PRIO_TID_FALLBACK,
};

const BULK_TX_COMMIT_ROWS: usize = 50_000;
const ANDROID_APP_UID_MOD: u64 = 100_000;
const DAY_NS: i64 = 86_400_000_000_000;
const DEFAULT_MAX_SLICE_DUR_NS: i64 = 2_000_000_000;
const TS_SAMPLE_CAP: usize = 4_000;

pub struct TraceDatabase {
    pub conn: Connection,
    pub db_path: PathBuf,
    pub budget: RuntimeMemoryBudget,
    pub start_ts_ns: i64,
    pub end_ts_ns: i64,
}

impl TraceDatabase {
    pub fn create_or_reset(cache_dir: &Path, budget: RuntimeMemoryBudget) -> EngineResult<Self> {
        std::fs::create_dir_all(cache_dir)?;
        let db_path = cache_dir.join("pt_active_trace.db");
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(cache_dir.join("pt_active_trace.db-wal"));
        let _ = std::fs::remove_file(cache_dir.join("pt_active_trace.db-shm"));
        let _ = std::fs::remove_file(cache_dir.join("pt_active_trace.db-journal"));

        let conn = Connection::open(&db_path)?;
        let sql_page = budget.page_size.clamp(512, 65536);
        // Point SQLite's disk temp sorter into `<cacheDir>/sqlite_tmp` so Android sandbox
        // permissions never force temp_store = FILE back into anonymous Scudo heap.
        let sqlite_tmp_dir = cache_dir.join("sqlite_tmp");
        let _ = std::fs::create_dir_all(&sqlite_tmp_dir);
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("SQLITE_TMPDIR", &sqlite_tmp_dir);
            std::env::set_var("TMPDIR", &sqlite_tmp_dir);
        }
        let escaped_tmp = sqlite_tmp_dir.to_string_lossy().replace('\'', "''");
        let _ = conn.execute_batch(&format!("PRAGMA temp_store_directory = '{escaped_tmp}';"));
        // Fast bulk-ingest mode with strictly bounded page cache for Android 17 safety.
        // Writer is closed and reopened READ_ONLY (journal_mode=DELETE) once indexes finish.
        let pragmas = format!(
            "PRAGMA page_size = {sql_page};
             PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA temp_store = FILE;
             PRAGMA cache_size = -1024;
             PRAGMA mmap_size = 0;
             PRAGMA foreign_keys = OFF;
             PRAGMA busy_timeout = 5000;"
        );
        conn.execute_batch(&pragmas)?;
        init_schema(&conn)?;
        register_custom_functions(&conn, 0, 0)?;

        Ok(Self {
            conn,
            db_path,
            budget,
            start_ts_ns: 0,
            end_ts_ns: 0,
        })
    }

    /// Re-open read-only connection on an existing DB path (e.g. background query thread).
    pub fn open_readonly(&self) -> EngineResult<Connection> {
        open_readonly_at(&self.db_path, self.budget, self.start_ts_ns, self.end_ts_ns)
    }

    /// Lightweight cache shrink suitable for `TRIM_MEMORY_UI_HIDDEN` (`level <= 20`)
    /// and post-scan/post-export steady-state trimming.
    /// Never invalidates open trace handles, metadata, or track tables.
    pub fn shrink_memory(&self) {
        let _ = self
            .conn
            .execute_batch("PRAGMA cache_size = -1024; PRAGMA shrink_memory;");
        purge_allocator_pages();
    }

    /// Deeper cache release suitable for `TRIM_MEMORY_BACKGROUND` and higher (`level >= 40`).
    pub fn trim_background_caches(&self) {
        let _ = self
            .conn
            .execute_batch("PRAGMA cache_size = -1024; PRAGMA shrink_memory;");
        purge_allocator_pages();
    }

    pub fn begin_ingest(&mut self, budget: RuntimeMemoryBudget) -> EngineResult<IngestSink<'_>> {
        self.conn.execute_batch("BEGIN;")?;
        let unmapped = ProcessRecord {
            upid: 0,
            pid: 0,
            ppid: 0,
            uid: 0,
            name: String::from("Kernel / Unmapped"),
            cmdline: String::new(),
            package_name: String::new(),
            is_android_app: false,
            is_debuggable: false,
        };
        Ok(IngestSink {
            db: self,
            budget,
            arena: StringArena::default(),
            next_upid: 1,
            next_utid: 1,
            next_track_id: 1,
            next_slice_id: 1,
            next_arg_set_id: 1,
            pid_to_upid: AHashMap::new(),
            tid_to_utid: AHashMap::new(),
            uid_to_package: AHashMap::new(),
            track_dedup_map: AHashMap::new(),
            track_idx_by_id: AHashMap::new(),
            relinked_utid_upid: AHashMap::new(),
            last_counter_by_track: AHashMap::new(),
            active_upids: AHashSet::with_capacity(512),
            counters_coalesced: 0,
            processes: vec![unmapped],
            threads: Vec::new(),
            thread_name_prio: Vec::new(),
            tracks: Vec::new(),
            slices: Vec::with_capacity(budget.batch_size),
            scheds: Vec::with_capacity(budget.batch_size),
            thread_states: Vec::with_capacity(budget.batch_size),
            counters: Vec::with_capacity(budget.batch_size),
            args: Vec::with_capacity(budget.batch_size),
            flows: Vec::new(),
            logs: Vec::new(),
            frames: Vec::new(),
            binders: Vec::new(),
            heap_objects: Vec::new(),
            heap_refs: Vec::new(),
            samples: Vec::new(),
            min_ts: i64::MAX,
            max_ts: i64::MIN,
            max_slice_dur: 0,
            sched_slice_ts_samples: Vec::with_capacity(TS_SAMPLE_CAP),
            sched_slice_ts_seen: 0,
            sched_slice_ts_stride: 1,
            slices_flushed: 0,
            scheds_flushed: 0,
            rows_in_tx: 0,
            tx_open: true,
        })
    }
}

/// Removes a SQLite database file along with any `-wal`, `-shm`, or `-journal` sidecars.
pub fn remove_db_files(db_path: &Path) {
    let _ = std::fs::remove_file(db_path);
    let base = db_path.as_os_str();
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut s = base.to_os_string();
        s.push(suffix);
        let _ = std::fs::remove_file(Path::new(&s));
    }
}

/// Opens an independent read-only WAL SQLite connection (safe to call from any Rayon worker).
pub fn open_readonly_at(
    db_path: &Path,
    budget: RuntimeMemoryBudget,
    start_ts_ns: i64,
    end_ts_ns: i64,
) -> EngineResult<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let pragmas = format!(
        "PRAGMA query_only = ON;
         PRAGMA cache_size = -2048;
         PRAGMA mmap_size = {};
         PRAGMA temp_store = FILE;
         PRAGMA busy_timeout = 5000;",
        budget.sqlite_mmap_bytes / 4
    );
    conn.execute_batch(&pragmas)?;
    register_custom_functions(&conn, start_ts_ns, end_ts_ns)?;
    Ok(conn)
}

/// Opens a lightweight read-only SQLite connection dedicated to exports/copy so exports
/// NEVER block `onTrimMemory`, viewport queries, or UI interactions.
pub fn open_export_readonly_at(
    db_path: &Path,
    start_ts_ns: i64,
    end_ts_ns: i64,
) -> EngineResult<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let cache_kb: i64 = -2048;
    let pragmas = format!(
        "PRAGMA query_only = ON;
         PRAGMA cache_size = {cache_kb};
         PRAGMA mmap_size = 0;
         PRAGMA temp_store = FILE;
         PRAGMA busy_timeout = 3000;"
    );
    conn.execute_batch(&pragmas)?;
    register_custom_functions(&conn, start_ts_ns, end_ts_ns)?;
    Ok(conn)
}

fn init_schema(conn: &Connection) -> EngineResult<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS process (
            upid INTEGER PRIMARY KEY,
            pid INTEGER NOT NULL,
            ppid INTEGER NOT NULL DEFAULT 0,
            uid INTEGER NOT NULL DEFAULT 0,
            name TEXT NOT NULL DEFAULT '',
            cmdline TEXT NOT NULL DEFAULT '',
            package_name TEXT NOT NULL DEFAULT '',
            is_android_app INTEGER NOT NULL DEFAULT 0,
            is_debuggable INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS thread (
            utid INTEGER PRIMARY KEY,
            tid INTEGER NOT NULL,
            upid INTEGER NOT NULL,
            name TEXT NOT NULL DEFAULT '',
            is_main_thread INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS track (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL DEFAULT '',
            track_type TEXT NOT NULL,
            upid INTEGER,
            utid INTEGER,
            parent_id INTEGER,
            unit TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS slice (
            id INTEGER PRIMARY KEY,
            track_id INTEGER NOT NULL,
            ts INTEGER NOT NULL,
            dur INTEGER NOT NULL,
            depth INTEGER NOT NULL DEFAULT 0,
            name TEXT NOT NULL DEFAULT '',
            category TEXT NOT NULL DEFAULT '',
            arg_set_id INTEGER,
            parent_id INTEGER,
            utid INTEGER,
            upid INTEGER,
            self_dur INTEGER NOT NULL DEFAULT 0,
            is_incomplete INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS sched (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            dur INTEGER NOT NULL,
            cpu INTEGER NOT NULL,
            utid INTEGER NOT NULL,
            end_state TEXT NOT NULL DEFAULT '',
            prio INTEGER NOT NULL DEFAULT 120
        );

        CREATE TABLE IF NOT EXISTS thread_state (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            dur INTEGER NOT NULL,
            utid INTEGER NOT NULL,
            cpu INTEGER NOT NULL DEFAULT -1,
            state TEXT NOT NULL,
            io_wait INTEGER NOT NULL DEFAULT 0,
            blocked_function TEXT NOT NULL DEFAULT '',
            waker_utid INTEGER
        );

        CREATE TABLE IF NOT EXISTS counter (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            track_id INTEGER NOT NULL,
            value REAL NOT NULL,
            arg_set_id INTEGER
        );

        CREATE TABLE IF NOT EXISTS args (
            arg_set_id INTEGER NOT NULL,
            key TEXT NOT NULL,
            value_type TEXT NOT NULL,
            int_value INTEGER,
            real_value REAL,
            string_value TEXT
        );

        CREATE TABLE IF NOT EXISTS flow (
            flow_id INTEGER NOT NULL,
            slice_out INTEGER NOT NULL,
            slice_in INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS android_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            upid INTEGER,
            utid INTEGER,
            pid INTEGER NOT NULL,
            tid INTEGER NOT NULL,
            prio INTEGER NOT NULL,
            tag TEXT NOT NULL DEFAULT '',
            msg TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS frame_timeline (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            dur INTEGER NOT NULL,
            upid INTEGER,
            pid INTEGER NOT NULL,
            layer_name TEXT NOT NULL DEFAULT '',
            display_frame_token INTEGER NOT NULL DEFAULT 0,
            surface_frame_token INTEGER NOT NULL DEFAULT 0,
            is_expected INTEGER NOT NULL DEFAULT 0,
            is_display_frame INTEGER NOT NULL DEFAULT 0,
            present_type TEXT NOT NULL DEFAULT '',
            jank_type INTEGER NOT NULL DEFAULT 0,
            jank_label TEXT NOT NULL DEFAULT '',
            on_time_finish INTEGER NOT NULL DEFAULT 1,
            gpu_composition INTEGER NOT NULL DEFAULT 0,
            is_jank INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS binder_txns (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            debug_id INTEGER NOT NULL,
            ts INTEGER NOT NULL,
            dur INTEGER NOT NULL,
            client_utid INTEGER NOT NULL,
            client_upid INTEGER NOT NULL,
            server_pid INTEGER NOT NULL,
            server_tid INTEGER NOT NULL,
            code INTEGER NOT NULL,
            flags INTEGER NOT NULL,
            is_reply INTEGER NOT NULL,
            interface_name TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS heap_graph_object (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            upid INTEGER NOT NULL,
            graph_object_id INTEGER NOT NULL,
            class_name TEXT NOT NULL,
            self_size INTEGER NOT NULL,
            root_type TEXT
        );

        CREATE TABLE IF NOT EXISTS heap_graph_reference (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            upid INTEGER NOT NULL,
            owner_object_id INTEGER NOT NULL,
            owned_object_id INTEGER NOT NULL,
            field_name TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS callstack_sample (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            upid INTEGER NOT NULL,
            utid INTEGER,
            source_type TEXT NOT NULL,
            callstack_key TEXT NOT NULL,
            self_count INTEGER NOT NULL,
            self_bytes INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS trace_metadata (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS trace_bounds (
            start_ts INTEGER NOT NULL,
            end_ts INTEGER NOT NULL
        );
        ",
    )?;
    Ok(())
}

fn create_secondary_indexes(conn: &Connection) -> EngineResult<()> {
    struct SoftHeapLimitGuard(i64);
    impl Drop for SoftHeapLimitGuard {
        fn drop(&mut self) {
            let restore = if self.0 > 0 && self.0 < 16 * 1024 * 1024 {
                self.0
            } else {
                16 * 1024 * 1024
            };
            // SAFETY: `sqlite3_soft_heap_limit64` is thread-safe and accepts positive limits.
            unsafe {
                rusqlite::ffi::sqlite3_soft_heap_limit64(restore);
            }
        }
    }

    // Temporarily cap SQLite soft heap to 8 MiB while building secondary indexes on large traces.
    // SAFETY: `sqlite3_soft_heap_limit64` is thread-safe and returns the previous soft heap limit.
    let prev_soft_limit = unsafe { rusqlite::ffi::sqlite3_soft_heap_limit64(8 * 1024 * 1024) };
    let _heap_guard = SoftHeapLimitGuard(prev_soft_limit);

    // Force SQLite's index sorter to spill to disk inside `<cacheDir>/sqlite_tmp` with a
    // strictly bounded 1 MiB cache to prevent Scudo size-class-64 page exhaustion on large traces.
    conn.execute_batch(
        "PRAGMA temp_store = FILE;
         PRAGMA cache_size = -1024;
         PRAGMA mmap_size = 0;",
    )?;

    // Build essential indexes sequentially, deliberately omitting `idx_slice_parent`
    // (children use `idx_slice_track_ts` and parent hops use O(1) ROWID lookup).
    // Shrink SQLite cache and purge allocator pages after each large index.
    let t0 = std::time::Instant::now();
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_slice_track_ts ON slice(track_id, ts);")?;
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    purge_allocator_pages();
    log::info!("Index idx_slice_track_ts built in {} ms", t0.elapsed().as_millis());

    let t1 = std::time::Instant::now();
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_sched_cpu_ts ON sched(cpu, ts, dur);")?;
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    purge_allocator_pages();
    log::info!("Index idx_sched_cpu_ts built in {} ms", t1.elapsed().as_millis());

    let t2 = std::time::Instant::now();
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_state_utid_ts ON thread_state(utid, ts);")?;
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    purge_allocator_pages();
    log::info!("Index idx_state_utid_ts built in {} ms", t2.elapsed().as_millis());

    let t3 = std::time::Instant::now();
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_counter_track_ts ON counter(track_id, ts);")?;
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    purge_allocator_pages();
    log::info!("Index idx_counter_track_ts built in {} ms", t3.elapsed().as_millis());

    let t4 = std::time::Instant::now();
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_frame_upid_ts ON frame_timeline(upid, ts);")?;
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    purge_allocator_pages();
    log::info!("Index idx_frame_upid_ts built in {} ms", t4.elapsed().as_millis());

    let t5 = std::time::Instant::now();
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_args_set_id ON args(arg_set_id, key);")?;
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
    purge_allocator_pages();
    log::info!("Index idx_args_set_id built in {} ms", t5.elapsed().as_millis());
    Ok(())
}

pub fn register_custom_functions(
    conn: &Connection,
    start_ts: i64,
    end_ts: i64,
) -> EngineResult<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;

    conn.create_scalar_function("TRACE_START", 0, flags, move |_| Ok(start_ts))?;
    conn.create_scalar_function("TRACE_END", 0, flags, move |_| Ok(end_ts))?;
    conn.create_scalar_function("DUR_MS", 1, flags, move |ctx| {
        let ns: i64 = ctx.get(0)?;
        Ok(ns as f64 / 1_000_000.0)
    })?;
    conn.create_scalar_function("TS_REL_MS", 1, flags, move |ctx| {
        let ts: i64 = ctx.get(0)?;
        Ok((ts - start_ts) as f64 / 1_000_000.0)
    })?;
    conn.create_scalar_function("EXTRACT_ARG", 2, FunctionFlags::SQLITE_UTF8, |ctx| {
        let arg_set_id: Option<i64> = ctx.get(0)?;
        let key: String = ctx.get(1)?;
        let Some(asid) = arg_set_id else {
            return Ok(None::<String>);
        };
        // SAFETY: `EXTRACT_ARG` executes synchronously on the active SQLite connection thread.
        let conn_ptr = unsafe { ctx.get_connection()? };
        let val: Result<Option<String>, _> = conn_ptr.query_row(
            "SELECT COALESCE(string_value, CAST(int_value AS TEXT), CAST(real_value AS TEXT))
             FROM args WHERE arg_set_id = ?1 AND key = ?2 LIMIT 1",
            params![asid, key],
            |row| row.get(0),
        );
        Ok(val.ok().flatten())
    })?;

    Ok(())
}

/// Returns the recorded maximum slice duration (clamped for safe B-Tree lookback queries).
pub fn query_max_slice_dur(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT value FROM trace_metadata WHERE key = 'max_slice_dur' LIMIT 1",
        [],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|s| s.parse::<i64>().ok())
    .unwrap_or(DEFAULT_MAX_SLICE_DUR_NS)
    .clamp(1_000_000, MAX_SLICE_LOOKBACK_CAP_NS)
}

fn query_percentile_or_max_ts(conn: &Connection, table: &str) -> Option<i64> {
    let cnt: i64 = conn
        .query_row(&format!("SELECT COUNT(*) FROM {table} WHERE ts > 0"), [], |r| r.get(0))
        .unwrap_or(0);
    if cnt <= 0 {
        return None;
    }
    if cnt >= 1_000 && cnt <= 250_000 {
        let offset = (cnt / 1_000).max(1);
        if let Ok(v) = conn.query_row(
            &format!("SELECT ts FROM {table} WHERE ts > 0 ORDER BY ts DESC LIMIT 1 OFFSET {offset}"),
            [],
            |r| r.get::<_, i64>(0),
        ) {
            if v > 0 {
                return Some(v);
            }
        }
    }
    conn.query_row(
        &format!("SELECT MAX(ts) FROM {table} WHERE ts > 0"),
        [],
        |r| r.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten()
    .filter(|&v| v > 0)
}

fn query_bounds_with_floor(conn: &Connection, sqls: &[&str]) -> (i64, i64) {
    let mut min_ts = i64::MAX;
    let mut max_ts = i64::MIN;

    for sql in sqls {
        if let Ok((lo, hi)) = conn.query_row(sql, [], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
        }) {
            if let Some(v) = lo {
                if v > 0 && v < min_ts {
                    min_ts = v;
                }
            }
            if let Some(v) = hi {
                if v > 0 && v > max_ts {
                    max_ts = v;
                }
            }
        }
    }

    if min_ts == i64::MAX || max_ts == i64::MIN {
        (0, 0)
    } else if max_ts < min_ts {
        (min_ts, min_ts)
    } else {
        (min_ts, max_ts)
    }
}

/// Computes cluster-anchored `(min_ts, max_ts)`:
/// 1. Anchors `anchor_max` from the 99.9th percentile (or `MAX(ts)`) of `sched` and `slice`.
/// 2. Computes true `min_ts` as `MIN(ts)` across `sched`, `slice`, `frame_timeline`, `android_logs`
///    within 24 hours (`86_400_000_000_000 ns`) of `anchor_max` — eliminating stray `~1 ms` stubs
///    that previously stretched traces to 33.7 days.
/// 3. For genuine low-uptime / synthetic traces where `anchor_max < 24h`, falls back to `ts > 0`.
pub fn compute_cluster_anchored_bounds(
    conn: &Connection,
    sampled_anchor_max: Option<i64>,
) -> (i64, i64) {
    let mut anchor_max = sampled_anchor_max.filter(|&v| v > 0).unwrap_or(0);
    if anchor_max <= 0 {
        for table in ["sched", "slice"] {
            if let Some(v) = query_percentile_or_max_ts(conn, table) {
                if v > anchor_max {
                    anchor_max = v;
                }
            }
        }
    }
    if anchor_max <= 0 {
        for table in ["frame_timeline", "android_logs", "thread_state", "counter", "binder_txns"] {
            if let Some(v) = query_percentile_or_max_ts(conn, table) {
                if v > anchor_max {
                    anchor_max = v;
                }
            }
        }
    }
    if anchor_max <= 0 {
        return (0, 0);
    }

    let (floor, ceiling) = if anchor_max >= DAY_NS {
        (
            anchor_max.saturating_sub(DAY_NS),
            anchor_max.saturating_add(60_000_000_000),
        )
    } else {
        (1, anchor_max.saturating_add(60_000_000_000))
    };

    let primary_sqls = [
        format!("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM sched WHERE ts >= {floor} AND ts <= {ceiling}"),
        format!("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM slice WHERE ts >= {floor} AND ts <= {ceiling}"),
        format!("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM frame_timeline WHERE ts >= {floor} AND ts <= {ceiling}"),
        format!("SELECT MIN(ts), MAX(ts) FROM android_logs WHERE ts >= {floor} AND ts <= {ceiling}"),
    ];
    let primary_refs: [&str; 4] = [
        primary_sqls[0].as_str(),
        primary_sqls[1].as_str(),
        primary_sqls[2].as_str(),
        primary_sqls[3].as_str(),
    ];
    let (p_lo, p_hi) = query_bounds_with_floor(conn, &primary_refs);
    if p_hi >= p_lo && p_lo > 0 {
        return (p_lo, p_hi);
    }

    let secondary_sqls = [
        format!("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM thread_state WHERE ts >= {floor} AND ts <= {ceiling}"),
        format!("SELECT MIN(ts), MAX(ts) FROM counter WHERE ts >= {floor} AND ts <= {ceiling}"),
        format!("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM binder_txns WHERE ts >= {floor} AND ts <= {ceiling}"),
        format!("SELECT MIN(ts), MAX(ts) FROM callstack_sample WHERE ts >= {floor} AND ts <= {ceiling}"),
    ];
    let secondary_refs: [&str; 4] = [
        secondary_sqls[0].as_str(),
        secondary_sqls[1].as_str(),
        secondary_sqls[2].as_str(),
        secondary_sqls[3].as_str(),
    ];
    let (s_lo, s_hi) = query_bounds_with_floor(conn, &secondary_refs);
    if s_hi >= s_lo && s_lo > 0 {
        return (s_lo, s_hi);
    }

    // Final safety fallback across positive timestamps.
    let any_positive = [
        "SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM sched WHERE ts > 0",
        "SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM slice WHERE ts > 0",
        "SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM frame_timeline WHERE ts > 0",
        "SELECT MIN(ts), MAX(ts) FROM android_logs WHERE ts > 0",
        "SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM thread_state WHERE ts > 0",
        "SELECT MIN(ts), MAX(ts) FROM counter WHERE ts > 0",
    ];
    query_bounds_with_floor(conn, &any_positive)
}

/// Queries cluster-anchored `(min_ts, max_ts)` directly from SQLite tables.
pub fn query_table_bounds(conn: &Connection) -> (i64, i64) {
    compute_cluster_anchored_bounds(conn, None)
}

/// Fast subquery-based process overview sorted with Android apps FIRST, ordered by
/// `(is_android_app DESC, bug_count DESC, slice_count + frame_count DESC, pid ASC)`.
pub fn list_processes_rich(
    conn: &Connection,
    bug_counts: &AHashMap<i64, usize>,
) -> EngineResult<Vec<ProcessOverviewItem>> {
    let mut stmt = conn.prepare(
        "SELECT
             p.upid,
             p.pid,
             p.uid,
             COALESCE(p.name, ''),
             COALESCE(p.package_name, ''),
             p.is_android_app,
             p.is_debuggable,
             COALESCE(sc.cnt, 0) AS slice_cnt,
             COALESCE(fc.cnt, 0) AS frame_cnt,
             COALESCE(tc.cnt, 0) AS thread_cnt,
             COALESCE(sc.min_ts, 0) AS s_min,
             COALESCE(sc.max_ts, 0) AS s_max,
             COALESCE(fc.min_ts, 0) AS f_min,
             COALESCE(fc.max_ts, 0) AS f_max,
             COALESCE(fc.jank_cnt, 0) AS jank_cnt
         FROM process p
         LEFT JOIN (
             SELECT upid, COUNT(*) AS cnt, MIN(ts) AS min_ts, MAX(ts + MAX(dur, 0)) AS max_ts
             FROM slice WHERE upid IS NOT NULL AND ts > 0 GROUP BY upid
         ) sc ON sc.upid = p.upid
         LEFT JOIN (
             SELECT upid,
                    COUNT(*) AS cnt,
                    MIN(ts) AS min_ts,
                    MAX(ts + MAX(dur, 0)) AS max_ts,
                    SUM(CASE
                        WHEN is_expected = 0
                         AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)
                         AND ((jank_type & ~2049) != 0 OR present_type = 'DROPPED' OR (present_type = 'LATE' AND dur > 16666667))
                        THEN 1 ELSE 0 END) AS jank_cnt
             FROM frame_timeline WHERE upid IS NOT NULL AND ts > 0 GROUP BY upid
         ) fc ON fc.upid = p.upid
         LEFT JOIN (SELECT upid, COUNT(*) AS cnt FROM thread GROUP BY upid) tc
             ON tc.upid = p.upid",
    )?;
    let mut items = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let upid: i64 = r.get(0)?;
        let pid: i32 = r.get(1)?;
        let uid: i32 = r.get(2)?;
        let raw_name: String = r.get(3)?;
        let package_name: String = r.get(4)?;
        let is_android_app: bool = r.get::<_, i32>(5)? != 0;
        let is_debuggable: bool = r.get::<_, i32>(6)? != 0;
        let slice_count: i64 = r.get(7)?;
        let frame_count: i64 = r.get(8)?;
        let thread_count: i64 = r.get(9)?;
        let s_min: i64 = r.get(10)?;
        let s_max: i64 = r.get(11)?;
        let f_min: i64 = r.get(12)?;
        let f_max: i64 = r.get(13)?;
        let jank_count: i64 = r.get(14)?;
        let bug_count = bug_counts.get(&upid).copied().unwrap_or(0);

        let min_ts = match (s_min > 0, f_min > 0) {
            (true, true) => s_min.min(f_min),
            (true, false) => s_min,
            (false, true) => f_min,
            (false, false) => 0,
        };
        let max_ts = s_max.max(f_max);

        let process_name = if !raw_name.is_empty() && !raw_name.starts_with("pid_") {
            raw_name
        } else if !package_name.is_empty() {
            package_name.clone()
        } else {
            format!("pid_{pid}")
        };
        let display_label = format!("{process_name} (PID {pid})");
        let formatted_stats = if slice_count > 0 && jank_count > 0 {
            format!(
                "{} slices • {} janks",
                crate::models::format_compact_count(slice_count),
                crate::models::format_compact_count(jank_count)
            )
        } else if slice_count > 0 && frame_count > 0 {
            format!(
                "{} slices • {} frames",
                crate::models::format_compact_count(slice_count),
                crate::models::format_compact_count(frame_count)
            )
        } else if slice_count > 0 {
            format!("{} slices", crate::models::format_compact_count(slice_count))
        } else if jank_count > 0 {
            format!(
                "{} frames • {} janks",
                crate::models::format_compact_count(frame_count),
                crate::models::format_compact_count(jank_count)
            )
        } else if frame_count > 0 {
            format!("{} frames", crate::models::format_compact_count(frame_count))
        } else {
            format!("{} threads", crate::models::format_compact_count(thread_count))
        };
        items.push(ProcessOverviewItem {
            upid,
            pid,
            uid,
            package_name,
            name: process_name.clone(),
            process_name,
            display_label,
            is_android_app,
            is_debuggable,
            slice_count,
            frame_count,
            thread_count,
            bug_count,
            min_ts,
            max_ts,
            app_min_ns: min_ts,
            app_max_ns: max_ts,
            slice_count_snake: slice_count,
            formatted_stats,
        });
    }

    items.sort_by(|a, b| {
        (b.upid > 0)
            .cmp(&(a.upid > 0))
            .then_with(|| b.is_android_app.cmp(&a.is_android_app))
            .then_with(|| b.bug_count.cmp(&a.bug_count))
            .then_with(|| (b.slice_count + b.frame_count).cmp(&(a.slice_count + a.frame_count)))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    items.truncate(300);
    Ok(items)
}

#[inline]
fn is_placeholder_name(name: &str) -> bool {
    name.is_empty() || name.starts_with("pid_")
}

#[inline]
fn should_replace_process_name(existing: &str, candidate: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    if is_placeholder_name(existing) {
        return true;
    }
    let existing_is_pkg = existing.contains('.');
    let candidate_is_pkg = candidate.contains('.');
    // Never let a short non-package kernel `comm` overwrite a full Android package/process name.
    if existing_is_pkg && !candidate_is_pkg {
        return false;
    }
    if !existing_is_pkg && candidate_is_pkg {
        return true;
    }
    // Never replace a longer name with a 15-byte truncated kernel comm.
    if candidate.len() <= 15 && existing.len() > candidate.len() {
        return false;
    }
    candidate.len() > existing.len()
}

/// Normalizes track names and strips ephemeral async cookie suffixes (`#12345`, ` (async 12345)`)
/// so a 1.15 GB trace produces ~1.5k–4k clean tracks instead of 80k+ duplicates.
fn normalize_track_name(track_type: u8, raw: &str) -> String {
    let cleaned = clean_proto_str(raw);
    if cleaned.is_empty() {
        return match track_type {
            1 => String::from("counter"),
            2 => String::from("async"),
            _ => String::from("thread"),
        };
    }
    if track_type == 2 {
        if let Some((prefix, suffix)) = cleaned.rsplit_once('#') {
            if !prefix.is_empty()
                && !suffix.is_empty()
                && suffix.chars().all(|c| c.is_ascii_digit() || c == '-')
            {
                return prefix.trim().to_string();
            }
        }
        if let Some((prefix, rest)) = cleaned.rsplit_once(" (async ") {
            if let Some(num) = rest.strip_suffix(')') {
                if !prefix.is_empty()
                    && !num.is_empty()
                    && num.chars().all(|c| c.is_ascii_digit() || c == '-')
                {
                    return prefix.trim().to_string();
                }
            }
        }
    }
    cleaned.to_string()
}

pub struct IngestSink<'a> {
    db: &'a mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    pub arena: StringArena,
    next_upid: i64,
    next_utid: i64,
    next_track_id: i64,
    next_slice_id: i64,
    next_arg_set_id: i64,
    pid_to_upid: AHashMap<i32, i64>,
    tid_to_utid: AHashMap<i32, i64>,
    uid_to_package: AHashMap<u64, PackageRecord>,
    track_dedup_map: AHashMap<(Option<i64>, Option<i64>, u8, String), i64>,
    track_idx_by_id: AHashMap<i64, usize>,
    relinked_utid_upid: AHashMap<i64, i64>,
    last_counter_by_track: AHashMap<i64, f64>,
    active_upids: AHashSet<i64>,
    pub counters_coalesced: u64,
    processes: Vec<ProcessRecord>,
    threads: Vec<ThreadRecord>,
    thread_name_prio: Vec<u8>,
    tracks: Vec<crate::models::TrackRecord>,
    slices: Vec<SliceRecord>,
    scheds: Vec<SchedRecord>,
    thread_states: Vec<ThreadStateRecord>,
    counters: Vec<CounterRecord>,
    args: Vec<ArgRecord>,
    flows: Vec<FlowRecord>,
    logs: Vec<AndroidLogRecord>,
    frames: Vec<FrameTimelineRecord>,
    binders: Vec<BinderTxnRecord>,
    heap_objects: Vec<HeapGraphObjectRecord>,
    heap_refs: Vec<HeapGraphReferenceRecord>,
    samples: Vec<CallstackSampleRecord>,
    pub min_ts: i64,
    pub max_ts: i64,
    max_slice_dur: i64,
    sched_slice_ts_samples: Vec<i64>,
    sched_slice_ts_seen: u64,
    sched_slice_ts_stride: u64,
    pub slices_flushed: u64,
    pub scheds_flushed: u64,
    rows_in_tx: usize,
    tx_open: bool,
}

impl<'a> IngestSink<'a> {
    #[inline]
    pub fn observe_ts(&mut self, ts: i64) {
        if ts <= MIN_VALID_TRACE_TS_NS {
            return;
        }
        if ts < self.min_ts {
            self.min_ts = ts;
        }
        if ts > self.max_ts {
            self.max_ts = ts;
        }
    }

    #[inline]
    fn mark_upid_active(&mut self, upid: i64) {
        if upid > 0 {
            self.active_upids.insert(upid);
        }
    }

    #[inline]
    fn mark_utid_active(&mut self, utid: i64) {
        if utid > 0 {
            if let Some(t) = self.threads.get((utid - 1) as usize) {
                if t.upid > 0 {
                    self.active_upids.insert(t.upid);
                }
            }
        }
    }

    #[inline]
    fn sample_sched_slice_ts(&mut self, ts: i64) {
        if ts <= 0 {
            return;
        }
        let idx = self.sched_slice_ts_seen;
        self.sched_slice_ts_seen = self.sched_slice_ts_seen.saturating_add(1);
        if idx % self.sched_slice_ts_stride != 0 {
            return;
        }
        if self.sched_slice_ts_samples.len() >= TS_SAMPLE_CAP {
            // Downsample by 2x in-place and double stride so memory stays strictly bounded (< 64 KB).
            let mut keep = 0usize;
            for i in (0..self.sched_slice_ts_samples.len()).step_by(2) {
                self.sched_slice_ts_samples[keep] = self.sched_slice_ts_samples[i];
                keep += 1;
            }
            self.sched_slice_ts_samples.truncate(keep);
            self.sched_slice_ts_stride = self.sched_slice_ts_stride.saturating_mul(2);
        }
        self.sched_slice_ts_samples.push(ts);
    }

    fn compute_sampled_anchor_max(&mut self) -> Option<i64> {
        if self.sched_slice_ts_samples.is_empty() {
            return None;
        }
        self.sched_slice_ts_samples.sort_unstable();
        let len = self.sched_slice_ts_samples.len();
        let idx = if len >= 1_000 {
            (((len - 1) as f64) * 0.999).round() as usize
        } else {
            len - 1
        };
        let v = self.sched_slice_ts_samples[idx.min(len - 1)];
        if v > 0 {
            Some(v)
        } else {
            None
        }
    }

    #[inline]
    fn proc_mut(&mut self, upid: i64) -> Option<&mut ProcessRecord> {
        if upid <= 0 {
            return None;
        }
        self.processes.get_mut(upid as usize)
    }

    #[inline]
    fn proc_ref(&self, upid: i64) -> Option<&ProcessRecord> {
        if upid < 0 {
            return None;
        }
        self.processes.get(upid as usize)
    }

    #[inline]
    pub fn total_slices_seen(&self) -> u64 {
        self.slices_flushed.saturating_add(self.slices.len() as u64)
    }

    #[inline]
    pub fn total_scheds_seen(&self) -> u64 {
        self.scheds_flushed.saturating_add(self.scheds.len() as u64)
    }

    #[inline]
    pub fn total_tracks_seen(&self) -> u64 {
        self.tracks.len() as u64
    }

    #[inline]
    pub fn next_slice_id(&mut self) -> i64 {
        let id = self.next_slice_id;
        self.next_slice_id += 1;
        id
    }

    #[inline]
    pub fn next_arg_set_id(&mut self) -> i64 {
        let id = self.next_arg_set_id;
        self.next_arg_set_id += 1;
        id
    }

    /// Registers an Android `PackageInfo` from `TracePacket.packages_list` (field 34),
    /// keyed by Android App ID (`uid % 100_000`) to handle multi-user profiles seamlessly.
    pub fn register_package_info(&mut self, pkg: PackageRecord) {
        let clean_name = clean_proto_str(&pkg.name);
        if clean_name.is_empty() {
            return;
        }
        let app_id = pkg.uid % ANDROID_APP_UID_MOD;
        let rec = PackageRecord {
            name: clean_name.to_string(),
            uid: pkg.uid,
            debuggable: pkg.debuggable,
            profileable_from_shell: pkg.profileable_from_shell,
            version_code: pkg.version_code,
        };
        self.uid_to_package
            .entry(app_id)
            .and_modify(|existing| {
                // Prefer exact primary-user entry or richer debuggable flag.
                if rec.debuggable {
                    existing.debuggable = true;
                }
                if rec.profileable_from_shell {
                    existing.profileable_from_shell = true;
                }
                if existing.name.is_empty() || (pkg.uid < ANDROID_APP_UID_MOD && existing.uid >= ANDROID_APP_UID_MOD) {
                    existing.name = rec.name.clone();
                    existing.uid = rec.uid;
                    existing.version_code = rec.version_code;
                }
            })
            .or_insert(rec);
    }

    /// Ensures a process entry strictly from a kernel 15-byte `comm` name (for known TGIDs).
    /// Returns synthetic `upid = 0` (`"Kernel / Unmapped"`) when `pid <= 0`.
    pub fn ensure_process_comm(&mut self, pid: i32, comm: &str) -> i64 {
        if pid <= 0 {
            return 0;
        }
        let clean_comm = clean_proto_str(comm);
        if let Some(&upid) = self.pid_to_upid.get(&pid) {
            if let Some(p) = self.proc_mut(upid) {
                if is_placeholder_name(&p.name) && !clean_comm.is_empty() {
                    p.name = clean_comm.to_string();
                }
            }
            return upid;
        }
        let upid = self.next_upid;
        self.next_upid += 1;
        self.pid_to_upid.insert(pid, upid);
        let name = if clean_comm.is_empty() {
            format!("pid_{pid}")
        } else {
            clean_comm.to_string()
        };
        self.processes.push(ProcessRecord {
            upid,
            pid,
            ppid: 0,
            uid: 0,
            name,
            cmdline: String::new(),
            package_name: String::new(),
            is_android_app: false,
            is_debuggable: false,
        });
        upid
    }

    pub fn ensure_process(&mut self, pid: i32, name: &str, cmdline: &str) -> i64 {
        if pid <= 0 {
            return 0;
        }
        let clean_name = clean_proto_str(name);
        let clean_cmd = clean_proto_str(cmdline);
        // Never treat a bare <= 15-byte non-package string copied as both `name` and `cmdline` as authoritative cmdline.
        let effective_cmd = if !clean_cmd.is_empty()
            && !(clean_cmd == clean_name
                && clean_cmd.len() <= 15
                && !clean_cmd.contains('.')
                && !clean_cmd.contains(':')
                && !clean_cmd.contains('/'))
        {
            clean_cmd
        } else {
            ""
        };

        if let Some(&upid) = self.pid_to_upid.get(&pid) {
            if !effective_cmd.is_empty() {
                self.update_process_meta(upid, 0, 0, clean_name, effective_cmd);
            } else if !clean_name.is_empty() {
                self.update_process_name(upid, clean_name);
            }
            return upid;
        }
        let upid = self.next_upid;
        self.next_upid += 1;
        self.pid_to_upid.insert(pid, upid);

        let pkg = extract_package_from_cmdline(effective_cmd)
            .or_else(|| {
                if is_android_package_name(clean_name) {
                    Some(clean_name)
                } else {
                    None
                }
            })
            .unwrap_or("")
            .to_string();

        let chosen_name = if !clean_name.is_empty() {
            clean_name.to_string()
        } else if !pkg.is_empty() {
            pkg.clone()
        } else {
            format!("pid_{pid}")
        };
        let is_app = !pkg.is_empty();
        self.processes.push(ProcessRecord {
            upid,
            pid,
            ppid: 0,
            uid: 0,
            name: chosen_name,
            cmdline: effective_cmd.to_string(),
            package_name: pkg,
            is_android_app: is_app,
            is_debuggable: false,
        });
        upid
    }

    pub fn update_process_name(&mut self, upid: i64, name: &str) {
        let clean = clean_proto_str(name);
        if clean.is_empty() {
            return;
        }
        if let Some(p) = self.proc_mut(upid) {
            if should_replace_process_name(&p.name, clean) {
                p.name = clean.to_string();
            }
            if p.package_name.is_empty() && is_android_package_name(clean) {
                p.package_name = clean.to_string();
                p.is_android_app = true;
            }
        }
    }

    pub fn update_process_uid(&mut self, upid: i64, uid: i32) {
        if uid <= 0 {
            return;
        }
        if let Some(p) = self.proc_mut(upid) {
            if p.uid <= 0 {
                p.uid = uid;
                if uid >= 10_000 {
                    p.is_android_app = true;
                }
            }
        }
    }

    pub fn update_process_meta(
        &mut self,
        upid: i64,
        ppid: i32,
        uid: i32,
        name: &str,
        cmdline: &str,
    ) {
        let clean_name = clean_proto_str(name);
        let clean_cmd = clean_proto_str(cmdline);
        let Some(p) = self.proc_mut(upid) else {
            return;
        };
        if ppid > 0 {
            p.ppid = ppid;
        }
        if uid > 0 {
            p.uid = uid;
            if uid >= 10_000 {
                p.is_android_app = true;
            }
        }
        if !clean_cmd.is_empty()
            && (p.cmdline.is_empty()
                || clean_cmd.len() >= p.cmdline.len()
                || clean_cmd.contains('.'))
        {
            p.cmdline = clean_cmd.to_string();
        }
        let cmd_first = extract_package_from_cmdline(clean_cmd);
        if let Some(pkg) = cmd_first {
            if p.package_name.is_empty() || !is_android_package_name(&p.package_name) {
                p.package_name = pkg.to_string();
            }
            p.is_android_app = true;
        } else if p.package_name.is_empty() && is_android_package_name(clean_name) {
            p.package_name = clean_name.to_string();
            p.is_android_app = true;
        }
        if !clean_name.is_empty() && should_replace_process_name(&p.name, clean_name) {
            p.name = clean_name.to_string();
        }
    }

    pub fn update_process_descriptor(&mut self, upid: i64, process_name: &str, cmdline: &str) {
        let clean_name = clean_proto_str(process_name);
        let clean_cmd = clean_proto_str(cmdline);
        let cmd0 = clean_cmd
            .split(|c: char| c == '\0' || c.is_ascii_whitespace())
            .find(|s| !s.is_empty())
            .unwrap_or("");
        let preferred = if !cmd0.is_empty() { cmd0 } else { clean_name };
        self.update_process_meta(upid, 0, 0, preferred, clean_cmd);
    }

    /// Secondary fallback resolving Android package name from SurfaceFlinger `layer_name`
    /// (e.g. `com.foo.bar/com.foo.bar.MainActivity#0`) when `cmdline` is absent.
    pub fn update_process_from_layer(&mut self, upid: i64, layer_name: &str) {
        let Some(pkg) = extract_package_from_layer(layer_name) else {
            return;
        };
        if let Some(p) = self.proc_mut(upid) {
            if p.package_name.is_empty() {
                p.package_name = pkg.to_string();
                p.is_android_app = true;
            }
            if should_replace_process_name(&p.name, pkg) {
                p.name = pkg.to_string();
            }
        }
    }

    /// Looks up or creates a thread WITHOUT inventing a fake `process` row when `tgid` is unknown.
    /// Unmapped threads stay under synthetic `upid = 0` (`"Kernel / Unmapped"`) until `ProcessTree`
    /// or `TrackDescriptor` links `tid -> pid`. Returns `(upid, utid)`.
    /// Looks up or creates a thread for `sched_switch` / `sched_waking`.
    /// Never infers `upid` from `pid_to_upid` when `tid` has not yet been explicitly mapped
    /// by `ProcessTree`, `TrackDescriptor`, or an `atrace` event with verified `tgid`.
    /// Unknown threads always stay at `upid = 0` (`"Kernel / Unmapped"`).
    pub fn ensure_thread_sched(&mut self, tid: i32, name: &str) -> (i64, i64) {
        if tid <= 0 {
            let utid = self.ensure_thread(0, 0, name);
            return (0, utid);
        }
        if let Some(&utid) = self.tid_to_utid.get(&tid) {
            let clean = clean_proto_str(name);
            if !clean.is_empty() {
                self.update_thread_name(utid, clean);
            }
            let upid = self
                .threads
                .get((utid - 1) as usize)
                .map(|t| t.upid)
                .unwrap_or(0);
            return (upid, utid);
        }
        let utid = self.ensure_thread(tid, 0, name);
        (0, utid)
    }

    pub fn ensure_thread_unmapped(&mut self, tid: i32, name: &str) -> (i64, i64) {
        if tid <= 0 {
            let utid = self.ensure_thread(0, 0, name);
            return (0, utid);
        }
        if let Some(&utid) = self.tid_to_utid.get(&tid) {
            let clean = clean_proto_str(name);
            if !clean.is_empty() {
                self.update_thread_name(utid, clean);
            }
            let upid = self
                .threads
                .get((utid - 1) as usize)
                .map(|t| t.upid)
                .unwrap_or(0);
            return (upid, utid);
        }
        let upid = if crate::parser::perfetto_decoder::is_foreign_daemon_thread(name) {
            0
        } else {
            self.pid_to_upid
                .get(&tid)
                .copied()
                .filter(|&u| {
                    u > 0
                        && self
                            .proc_ref(u)
                            .map(|p| p.pid == tid && p.pid != 2 && p.ppid != 2)
                            .unwrap_or(false)
                })
                .unwrap_or(0)
        };
        let utid = self.ensure_thread(tid, upid, name);
        (upid, utid)
    }

    pub fn ensure_thread(&mut self, tid: i32, upid: i64, name: &str) -> i64 {
        let clean = clean_proto_str(name);
        let is_kernel_proc = upid > 0
            && self
                .proc_ref(upid)
                .map(|p| p.pid == 2 || p.ppid == 2)
                .unwrap_or(false);
        let safe_upid = if crate::parser::perfetto_decoder::is_foreign_daemon_thread(clean) || is_kernel_proc {
            0
        } else {
            upid.max(0)
        };
        if let Some(&utid) = self.tid_to_utid.get(&tid) {
            if !clean.is_empty() {
                self.update_thread_name(utid, clean);
            }
            if safe_upid > 0 {
                let (needs_relink, existing_is_kthread) = self
                    .threads
                    .get((utid - 1) as usize)
                    .map(|t| (t.upid == 0, crate::parser::perfetto_decoder::is_foreign_daemon_thread(&t.name)))
                    .unwrap_or((false, false));
                if needs_relink && !existing_is_kthread {
                    let proc_pid = self.proc_ref(safe_upid).map(|p| p.pid).unwrap_or(-1);
                    if let Some(t) = self.threads.get_mut((utid - 1) as usize) {
                        t.upid = safe_upid;
                        t.is_main_thread = tid > 0 && tid == proc_pid;
                        if t.is_main_thread {
                            t.name = String::from("main");
                        }
                    }
                    self.relinked_utid_upid.insert(utid, safe_upid);
                    // Promote any unmapped thread tracks for this utid to its real process upid.
                    for tr in &mut self.tracks {
                        if tr.utid == Some(utid) && tr.upid == Some(0) {
                            let old_key = (Some(0), Some(utid), 0u8, String::new());
                            self.track_dedup_map.remove(&old_key);
                            tr.upid = Some(safe_upid);
                            let new_key = (Some(safe_upid), Some(utid), 0u8, String::new());
                            self.track_dedup_map.entry(new_key).or_insert(tr.id);
                        }
                    }
                }
            }
            return utid;
        }
        let utid = self.next_utid;
        self.next_utid += 1;
        self.tid_to_utid.insert(tid, utid);
        let is_main = if safe_upid > 0 {
            self.proc_ref(safe_upid).map(|p| p.pid == tid).unwrap_or(false)
        } else {
            false
        };
        self.threads.push(ThreadRecord {
            utid,
            tid,
            upid: safe_upid,
            name: if is_main {
                String::from("main")
            } else if clean.is_empty() {
                format!("tid_{tid}")
            } else {
                clean.to_string()
            },
            is_main_thread: is_main,
        });
        self.thread_name_prio.push(if is_main {
            THREAD_NAME_PRIO_MAIN_FALLBACK
        } else if clean.is_empty() {
            THREAD_NAME_PRIO_TID_FALLBACK
        } else {
            THREAD_NAME_PRIO_SCHED_SWITCH
        });
        utid
    }

    /// Updates a thread's name respecting explicit source priority:
    /// `TrackDescriptor (5) > ProcessTree (4) > sched_switch (3) > waking (2) > main (1) > tid_ (0)`.
    /// Main threads (`tid == process.pid`) are always kept canonically named `"main"`.
    pub fn update_thread_name_prio(&mut self, utid: i64, name: &str, prio: u8) {
        let clean = clean_proto_str(name);
        if clean.is_empty() || utid <= 0 {
            return;
        }
        let idx = (utid - 1) as usize;
        let Some(t) = self.threads.get_mut(idx) else {
            return;
        };
        if t.is_main_thread {
            t.name = String::from("main");
            for tr in &mut self.tracks {
                if tr.utid == Some(utid) && tr.track_type == "thread" {
                    tr.name = String::from("main");
                }
            }
            return;
        }
        let cur_prio = self.thread_name_prio.get(idx).copied().unwrap_or(0);
        let cur_is_placeholder = t.name.is_empty() || t.name.starts_with("tid_");
        let new_is_placeholder = clean.starts_with("tid_");
        if new_is_placeholder && !cur_is_placeholder {
            return;
        }
        let should_update = cur_is_placeholder
            || prio > cur_prio
            || (prio == cur_prio && clean.len() > t.name.len() && !t.name.contains('.'));
        if should_update {
            t.name = clean.to_string();
            if let Some(p) = self.thread_name_prio.get_mut(idx) {
                *p = prio;
            }
            for tr in &mut self.tracks {
                if tr.utid == Some(utid)
                    && tr.track_type == "thread"
                    && (tr.name.is_empty()
                        || tr.name.starts_with("tid_")
                        || tr.name.starts_with("Thread "))
                {
                    tr.name = clean.to_string();
                }
            }
        }
    }

    pub fn update_thread_name(&mut self, utid: i64, name: &str) {
        self.update_thread_name_prio(utid, name, THREAD_NAME_PRIO_SCHED_SWITCH);
    }

    /// Deduplicates strictly on `(upid, utid, track_type, name)`.
    pub fn ensure_thread_track(&mut self, utid: i64, upid: i64, name: &str) -> i64 {
        let clean = clean_proto_str(name);
        let key_name = if clean.is_empty() {
            String::new()
        } else {
            normalize_track_name(0, clean)
        };
        let key = (Some(upid), Some(utid), 0u8, key_name);
        if let Some(&id) = self.track_dedup_map.get(&key) {
            if !clean.is_empty() {
                if let Some(&idx) = self.track_idx_by_id.get(&id) {
                    if let Some(tr) = self.tracks.get_mut(idx) {
                        if tr.name.is_empty()
                            || tr.name.starts_with("tid_")
                            || tr.name.starts_with("Thread ")
                        {
                            tr.name = clean.to_string();
                        }
                    }
                }
            }
            return id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        let tname = if clean.is_empty() {
            self.threads
                .get((utid - 1) as usize)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| format!("Thread {utid}"))
        } else {
            clean.to_string()
        };
        let idx = self.tracks.len();
        self.tracks.push(crate::models::TrackRecord {
            id,
            name: tname,
            track_type: String::from("thread"),
            upid: Some(upid),
            utid: Some(utid),
            parent_id: None,
            unit: String::new(),
        });
        self.track_dedup_map.insert(key, id);
        self.track_idx_by_id.insert(id, idx);
        self.mark_upid_active(upid);
        id
    }

    /// Deduplicates counter tracks strictly by `(upid, utid, "counter", normalized_name)`.
    pub fn ensure_counter_track(
        &mut self,
        name: &str,
        upid: Option<i64>,
        utid: Option<i64>,
        unit: &str,
    ) -> i64 {
        let norm = normalize_track_name(1, name);
        let key = (upid, utid, 1u8, norm.clone());
        if let Some(&id) = self.track_dedup_map.get(&key) {
            return id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        let idx = self.tracks.len();
        self.tracks.push(crate::models::TrackRecord {
            id,
            name: norm,
            track_type: String::from("counter"),
            upid,
            utid,
            parent_id: None,
            unit: unit.to_string(),
        });
        self.track_dedup_map.insert(key, id);
        self.track_idx_by_id.insert(id, idx);
        if let Some(u) = upid {
            self.mark_upid_active(u);
        }
        id
    }

    /// Deduplicates async tracks strictly by `(upid, None, "async", normalized_name)`
    /// (stripping ephemeral cookie suffixes like `#12345`).
    pub fn ensure_async_track(&mut self, name: &str, upid: Option<i64>) -> i64 {
        let norm = normalize_track_name(2, name);
        let key = (upid, None, 2u8, norm.clone());
        if let Some(&id) = self.track_dedup_map.get(&key) {
            return id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        let idx = self.tracks.len();
        self.tracks.push(crate::models::TrackRecord {
            id,
            name: norm,
            track_type: String::from("async"),
            upid,
            utid: None,
            parent_id: None,
            unit: String::new(),
        });
        self.track_dedup_map.insert(key, id);
        self.track_idx_by_id.insert(id, idx);
        if let Some(u) = upid {
            self.mark_upid_active(u);
        }
        id
    }

    #[inline]
    pub fn push_slice(&mut self, rec: SliceRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        self.sample_sched_slice_ts(rec.ts);
        if !rec.is_incomplete && rec.dur > 0 {
            let end_ts = rec.ts.saturating_add(rec.dur);
            self.observe_ts(end_ts);
            if rec.dur <= MAX_SLICE_LOOKBACK_CAP_NS && rec.dur > self.max_slice_dur {
                self.max_slice_dur = rec.dur;
            }
        }
        if let Some(u) = rec.upid {
            self.mark_upid_active(u);
        }
        if let Some(ut) = rec.utid {
            self.mark_utid_active(ut);
        }
        self.slices.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_sched(&mut self, rec: SchedRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        self.sample_sched_slice_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        self.mark_utid_active(rec.utid);
        self.scheds.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_thread_state(&mut self, rec: ThreadStateRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        self.mark_utid_active(rec.utid);
        self.thread_states.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_counter(&mut self, rec: CounterRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.arg_set_id.is_none() {
            if let Some(&prev) = self.last_counter_by_track.get(&rec.track_id) {
                if prev.to_bits() == rec.value.to_bits() {
                    self.counters_coalesced = self.counters_coalesced.saturating_add(1);
                    return Ok(());
                }
            }
            self.last_counter_by_track.insert(rec.track_id, rec.value);
        }
        self.counters.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_arg(&mut self, rec: ArgRecord) -> EngineResult<()> {
        self.args.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_flow(&mut self, rec: FlowRecord) -> EngineResult<()> {
        self.flows.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_log(&mut self, rec: AndroidLogRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if let Some(u) = rec.upid {
            self.mark_upid_active(u);
        }
        if let Some(ut) = rec.utid {
            self.mark_utid_active(ut);
        }
        self.logs.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_frame(&mut self, rec: FrameTimelineRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        if let Some(u) = rec.upid {
            self.mark_upid_active(u);
        }
        self.frames.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_binder_txn(&mut self, rec: BinderTxnRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        self.mark_upid_active(rec.client_upid);
        self.mark_utid_active(rec.client_utid);
        self.binders.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_heap_object(&mut self, rec: HeapGraphObjectRecord) -> EngineResult<()> {
        self.mark_upid_active(rec.upid);
        self.heap_objects.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_heap_ref(&mut self, rec: HeapGraphReferenceRecord) -> EngineResult<()> {
        self.mark_upid_active(rec.upid);
        self.heap_refs.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_callstack_sample(&mut self, rec: CallstackSampleRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        self.mark_upid_active(rec.upid);
        self.samples.push(rec);
        self.flush_if_needed()
    }

    pub fn flush_if_needed(&mut self) -> EngineResult<()> {
        let cap = self.budget.batch_size;
        if self.slices.len() >= cap
            || self.scheds.len() >= cap
            || self.thread_states.len() >= cap
            || self.counters.len() >= cap
            || self.args.len() >= cap
            || self.flows.len() >= cap
            || self.logs.len() >= cap
            || self.frames.len() >= cap
            || self.binders.len() >= cap
            || self.heap_objects.len() >= cap
            || self.heap_refs.len() >= cap
            || self.samples.len() >= cap
        {
            self.flush_all()?;
        }
        Ok(())
    }

    fn ensure_tx_open(&mut self) -> EngineResult<()> {
        if !self.tx_open {
            self.db.conn.execute_batch("BEGIN;")?;
            self.tx_open = true;
            self.rows_in_tx = 0;
        }
        Ok(())
    }

    fn commit_tx(&mut self) -> EngineResult<()> {
        if self.tx_open {
            self.db.conn.execute_batch("COMMIT;")?;
            self.tx_open = false;
            self.rows_in_tx = 0;
        }
        Ok(())
    }

    /// Flushes in-memory 10k-row Vec batches into unindexed flat SQLite tables (deferring
    /// ALL secondary covering B-Tree indexes to `finalize_with_meta`), committing every 50k rows.
    pub fn flush_all(&mut self) -> EngineResult<()> {
        let mut flushed_now = 0usize;
        self.ensure_tx_open()?;

        if !self.slices.is_empty() {
            let cnt = self.slices.len();
            let mut stmt_s = self.db.conn.prepare_cached(
                "INSERT INTO slice(id, track_id, ts, dur, depth, name, category, arg_set_id, parent_id, utid, upid, self_dur, is_incomplete)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            for s in self.slices.drain(..) {
                let name = self.arena.resolve(s.name_id);
                let cat = self.arena.resolve(s.category_id);
                let resolved_upid = match (s.upid, s.utid) {
                    (Some(0), Some(utid)) => self
                        .threads
                        .get((utid - 1) as usize)
                        .map(|t| t.upid)
                        .or(Some(0)),
                    (other, _) => other,
                };
                stmt_s.execute(params![
                    s.id,
                    s.track_id,
                    s.ts,
                    s.dur,
                    s.depth,
                    name,
                    cat,
                    s.arg_set_id,
                    s.parent_id,
                    s.utid,
                    resolved_upid,
                    s.self_dur,
                    if s.is_incomplete { 1 } else { 0 }
                ])?;
            }
            self.slices_flushed = self.slices_flushed.saturating_add(cnt as u64);
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.scheds.is_empty() {
            let cnt = self.scheds.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO sched(ts, dur, cpu, utid, end_state, prio) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for r in self.scheds.drain(..) {
                let state = self.arena.resolve(r.end_state_id);
                stmt.execute(params![r.ts, r.dur, r.cpu, r.utid, state, r.prio])?;
            }
            self.scheds_flushed = self.scheds_flushed.saturating_add(cnt as u64);
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.thread_states.is_empty() {
            let cnt = self.thread_states.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO thread_state(ts, dur, utid, cpu, state, io_wait, blocked_function, waker_utid)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for r in self.thread_states.drain(..) {
                let bf = self.arena.resolve(r.blocked_function_id);
                stmt.execute(params![
                    r.ts,
                    r.dur,
                    r.utid,
                    r.cpu,
                    r.state.as_str(),
                    r.io_wait as i32,
                    bf,
                    r.waker_utid
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.counters.is_empty() {
            let cnt = self.counters.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO counter(ts, track_id, value, arg_set_id) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for r in self.counters.drain(..) {
                stmt.execute(params![r.ts, r.track_id, r.value, r.arg_set_id])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.args.is_empty() {
            let cnt = self.args.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO args(arg_set_id, key, value_type, int_value, real_value, string_value)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for r in self.args.drain(..) {
                stmt.execute(params![
                    r.arg_set_id,
                    r.key,
                    r.value_type,
                    r.int_value,
                    r.real_value,
                    r.string_value
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.flows.is_empty() {
            let cnt = self.flows.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO flow(flow_id, slice_out, slice_in) VALUES (?1, ?2, ?3)",
            )?;
            for r in self.flows.drain(..) {
                stmt.execute(params![r.flow_id, r.slice_out, r.slice_in])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.logs.is_empty() {
            let cnt = self.logs.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO android_logs(ts, upid, utid, pid, tid, prio, tag, msg)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for r in self.logs.drain(..) {
                stmt.execute(params![
                    r.ts, r.upid, r.utid, r.pid, r.tid, r.prio, r.tag, r.msg
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.frames.is_empty() {
            let cnt = self.frames.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO frame_timeline(ts, dur, upid, pid, layer_name, display_frame_token, surface_frame_token, is_expected, is_display_frame, present_type, jank_type, jank_label, on_time_finish, gpu_composition, is_jank)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            )?;
            for r in self.frames.drain(..) {
                let is_jank = !r.is_expected
                    && is_effective_frame_jank(r.jank_type, &r.present_type, r.dur);
                let jank_label = if is_real_jank_type(r.jank_type) {
                    decode_jank_type_label(r.jank_type)
                } else if r.present_type == "DROPPED" {
                    String::from("DroppedFrame")
                } else if r.present_type == "LATE" && r.dur > 16_666_667 {
                    String::from("LatePresent")
                } else if is_non_animating_only(r.jank_type) {
                    String::from("NonAnimating")
                } else if r.jank_type == 1 {
                    String::from("None")
                } else if r.jank_type == 0 {
                    String::from("Unspecified")
                } else {
                    r.jank_label
                };
                stmt.execute(params![
                    r.ts,
                    r.dur,
                    r.upid,
                    r.pid,
                    r.layer_name,
                    r.display_frame_token,
                    r.surface_frame_token,
                    if r.is_expected { 1 } else { 0 },
                    if r.is_display_frame { 1 } else { 0 },
                    r.present_type,
                    r.jank_type,
                    jank_label,
                    if r.on_time_finish { 1 } else { 0 },
                    if r.gpu_composition { 1 } else { 0 },
                    if is_jank { 1 } else { 0 },
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.binders.is_empty() {
            let cnt = self.binders.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO binder_txns(debug_id, ts, dur, client_utid, client_upid, server_pid, server_tid, code, flags, is_reply, interface_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for r in self.binders.drain(..) {
                stmt.execute(params![
                    r.debug_id,
                    r.ts,
                    r.dur,
                    r.client_utid,
                    r.client_upid,
                    r.server_pid,
                    r.server_tid,
                    r.code,
                    r.flags,
                    if r.is_reply { 1 } else { 0 },
                    r.interface_name
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.heap_objects.is_empty() {
            let cnt = self.heap_objects.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO heap_graph_object(upid, graph_object_id, class_name, self_size, root_type)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for r in self.heap_objects.drain(..) {
                stmt.execute(params![
                    r.upid,
                    r.graph_object_id,
                    r.class_name,
                    r.self_size,
                    r.root_type
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.heap_refs.is_empty() {
            let cnt = self.heap_refs.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO heap_graph_reference(upid, owner_object_id, owned_object_id, field_name)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for r in self.heap_refs.drain(..) {
                let fname = self.arena.resolve(r.field_name_id);
                stmt.execute(params![r.upid, r.owner_object_id, r.owned_object_id, fname])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        if !self.samples.is_empty() {
            let cnt = self.samples.len();
            let mut stmt = self.db.conn.prepare_cached(
                "INSERT INTO callstack_sample(ts, upid, utid, source_type, callstack_key, self_count, self_bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for r in self.samples.drain(..) {
                stmt.execute(params![
                    r.ts,
                    r.upid,
                    r.utid,
                    r.source_type,
                    r.callstack_key,
                    r.self_count,
                    r.self_bytes
                ])?;
            }
            flushed_now = flushed_now.saturating_add(cnt);
        }

        self.rows_in_tx = self.rows_in_tx.saturating_add(flushed_now);
        if self.rows_in_tx >= BULK_TX_COMMIT_ROWS {
            self.commit_tx()?;
            self.ensure_tx_open()?;
        }
        Ok(())
    }

    fn resolve_android_packages(&mut self) {
        let mut resolved_apps = 0usize;
        for p in &mut self.processes {
            if p.upid == 0 {
                p.name = String::from("Kernel / Unmapped");
                p.package_name.clear();
                p.is_android_app = false;
                p.is_debuggable = false;
                continue;
            }
            let app_id = if p.uid > 0 {
                Some((p.uid as u64) % ANDROID_APP_UID_MOD)
            } else {
                None
            };
            let pkg_info = app_id.and_then(|aid| self.uid_to_package.get(&aid));

            let cmd0 = p
                .cmdline
                .split(|c: char| c == '\0' || c.is_ascii_whitespace())
                .find(|s| !s.is_empty())
                .unwrap_or("");
            let pkg_from_cmd = extract_package_from_cmdline(&p.cmdline);

            let best_pkg = pkg_info
                .map(|info| info.name.as_str())
                .or(pkg_from_cmd)
                .or_else(|| {
                    if is_android_package_name(&p.package_name) {
                        Some(p.package_name.as_str())
                    } else if is_android_package_name(&p.name) {
                        Some(p.name.as_str())
                    } else {
                        None
                    }
                })
                .unwrap_or("")
                .to_string();

            if let Some(info) = pkg_info {
                if info.debuggable {
                    p.is_debuggable = true;
                }
            }

            // Priority: cmdline[0] (full package or package:service) > ProcessDescriptor/existing full name > package_name > pid_<pid>.
            let best_name = if !cmd0.is_empty() && (cmd0.contains('.') || should_replace_process_name(&p.name, cmd0)) {
                cmd0.to_string()
            } else if !p.name.is_empty() && !p.name.starts_with("pid_") && (p.name.contains('.') || best_pkg.is_empty()) {
                p.name.clone()
            } else if !best_pkg.is_empty() {
                best_pkg.clone()
            } else if !p.name.is_empty() {
                p.name.clone()
            } else {
                format!("pid_{}", p.pid)
            };

            p.is_android_app = !best_pkg.is_empty() || p.uid >= 10_000 || is_android_package_name(cmd0);
            p.package_name = best_pkg;
            p.name = best_name;
            if p.is_android_app {
                resolved_apps += 1;
            }
        }
        // Always display main threads (`tid == process.pid` / `is_main_thread == true`) as canonical `"main"`,
        // never a truncated 15-byte kernel comm like `"tto.ptbugfinder"`.
        let mut renamed_threads: AHashMap<i64, String> = AHashMap::new();
        let mut main_utids: AHashSet<i64> = AHashSet::new();
        let proc_pids: AHashMap<i64, i32> = self
            .processes
            .iter()
            .filter(|p| p.upid > 0 && p.pid > 0)
            .map(|p| (p.upid, p.pid))
            .collect();
        // Detach any kernel threads or foreign vendor daemons (e.g. rcuop/*, kworker/*, fas_looper, sensors.*)
        // from user Android app processes.
        let mut kernel_utids: AHashSet<i64> = AHashSet::new();
        for (idx, t) in self.threads.iter_mut().enumerate() {
            if crate::parser::perfetto_decoder::is_foreign_daemon_thread(&t.name) {
                t.upid = 0;
                t.is_main_thread = false;
                kernel_utids.insert(t.utid);
                continue;
            }
            if !t.is_main_thread && t.upid > 0 && t.tid > 0 {
                if proc_pids.get(&t.upid) == Some(&t.tid) {
                    t.is_main_thread = true;
                }
            }
            if t.is_main_thread {
                t.name = String::from("main");
                if let Some(p) = self.thread_name_prio.get_mut(idx) {
                    if *p < THREAD_NAME_PRIO_MAIN_FALLBACK {
                        *p = THREAD_NAME_PRIO_MAIN_FALLBACK;
                    }
                }
                main_utids.insert(t.utid);
                renamed_threads.insert(t.utid, t.name.clone());
            } else if !t.name.is_empty() && !t.name.starts_with("tid_") {
                renamed_threads.insert(t.utid, t.name.clone());
            }
        }
        for tr in &mut self.tracks {
            if tr.track_type == "thread" {
                if let Some(utid) = tr.utid {
                    if kernel_utids.contains(&utid) {
                        tr.upid = Some(0);
                    } else if main_utids.contains(&utid) {
                        tr.name = String::from("main");
                    } else if tr.name.is_empty()
                        || tr.name.starts_with("tid_")
                        || tr.name.starts_with("Thread ")
                    {
                        if let Some(real_name) = renamed_threads.get(&utid) {
                            tr.name = real_name.clone();
                        }
                    }
                }
            }
        }
        drop(kernel_utids);
        drop(main_utids);
        drop(renamed_threads);
        log::info!(
            "Resolved {} Android app packages across {} processes ({} packages_list entries, {} deduplicated tracks)",
            resolved_apps,
            self.processes.len(),
            self.uid_to_package.len(),
            self.tracks.len()
        );
    }

    pub fn finalize(
        self,
        format: TraceFormat,
        file_size_bytes: u64,
        packets_lost: i64,
    ) -> EngineResult<TraceSummary> {
        self.finalize_with_meta(
            format,
            format.as_str(),
            "unknown",
            0,
            0,
            file_size_bytes,
            packets_lost,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finalize_with_meta(
        mut self,
        format: TraceFormat,
        format_label: &str,
        ingestion_mode: &str,
        packets_decoded: u64,
        compressed_packets: u64,
        file_size_bytes: u64,
        packets_lost: i64,
    ) -> EngineResult<TraceSummary> {
        self.flush_all()?;
        self.commit_tx()?;
        self.resolve_android_packages();

        // Include relinked process upids and track owners before filtering orphan processes.
        for &new_upid in self.relinked_utid_upid.values() {
            if new_upid > 0 {
                self.active_upids.insert(new_upid);
            }
        }
        for tr in &self.tracks {
            if let Some(u) = tr.upid {
                if u > 0 {
                    self.active_upids.insert(u);
                }
            }
        }

        // Commit entity tables in one transaction (skipping zero-event orphan processes upfront).
        let mut skipped_orphans = 0usize;
        {
            let tx = self.db.conn.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT OR REPLACE INTO process(upid, pid, ppid, uid, name, cmdline, package_name, is_android_app, is_debuggable)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )?;
                for p in &self.processes {
                    if p.upid > 0 && !p.is_android_app && !self.active_upids.contains(&p.upid) {
                        skipped_orphans += 1;
                        continue;
                    }
                    stmt.execute(params![
                        p.upid,
                        p.pid,
                        p.ppid,
                        p.uid,
                        p.name,
                        p.cmdline,
                        p.package_name,
                        if p.is_android_app { 1 } else { 0 },
                        if p.is_debuggable { 1 } else { 0 }
                    ])?;
                }
            }
            {
                let mut stmt = tx.prepare(
                    "INSERT OR REPLACE INTO thread(utid, tid, upid, name, is_main_thread)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for t in &self.threads {
                    stmt.execute(params![
                        t.utid,
                        t.tid,
                        t.upid,
                        t.name,
                        if t.is_main_thread { 1 } else { 0 }
                    ])?;
                }
            }
            {
                let mut stmt = tx.prepare(
                    "INSERT OR REPLACE INTO track(id, name, track_type, upid, utid, parent_id, unit)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                for tr in &self.tracks {
                    stmt.execute(params![
                        tr.id,
                        tr.name,
                        tr.track_type,
                        tr.upid,
                        tr.utid,
                        tr.parent_id,
                        tr.unit
                    ])?;
                }
            }
            tx.commit()?;
        }

        // Capture relinked thread tracks and sampled timestamp anchor BEFORE releasing all ingest staging.
        let relink_tracks: Vec<(i64, i64)> = if !self.relinked_utid_upid.is_empty() {
            self.tracks
                .iter()
                .filter_map(|tr| {
                    let utid = tr.utid?;
                    let &new_upid = self.relinked_utid_upid.get(&utid)?;
                    if new_upid > 0 {
                        Some((new_upid, tr.id))
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let sampled_anchor = self.compute_sampled_anchor_max();

        // Explicitly drop/shrink ALL ingest staging Vecs, string interning arena, and lookup maps
        // and purge allocator pages BEFORE running CREATE INDEX to avoid Scudo size-class-64 spikes.
        self.arena.clear_and_shrink();
        self.pid_to_upid.clear();
        self.pid_to_upid.shrink_to_fit();
        self.tid_to_utid.clear();
        self.tid_to_utid.shrink_to_fit();
        self.uid_to_package.clear();
        self.uid_to_package.shrink_to_fit();
        self.track_dedup_map.clear();
        self.track_dedup_map.shrink_to_fit();
        self.track_idx_by_id.clear();
        self.track_idx_by_id.shrink_to_fit();
        self.relinked_utid_upid.clear();
        self.relinked_utid_upid.shrink_to_fit();
        self.last_counter_by_track.clear();
        self.last_counter_by_track.shrink_to_fit();
        self.active_upids.clear();
        self.active_upids.shrink_to_fit();
        self.processes.clear();
        self.processes.shrink_to_fit();
        self.threads.clear();
        self.threads.shrink_to_fit();
        self.thread_name_prio.clear();
        self.thread_name_prio.shrink_to_fit();
        self.tracks.clear();
        self.tracks.shrink_to_fit();
        self.slices.clear();
        self.slices.shrink_to_fit();
        self.scheds.clear();
        self.scheds.shrink_to_fit();
        self.thread_states.clear();
        self.thread_states.shrink_to_fit();
        self.counters.clear();
        self.counters.shrink_to_fit();
        self.args.clear();
        self.args.shrink_to_fit();
        self.flows.clear();
        self.flows.shrink_to_fit();
        self.logs.clear();
        self.logs.shrink_to_fit();
        self.frames.clear();
        self.frames.shrink_to_fit();
        self.binders.clear();
        self.binders.shrink_to_fit();
        self.heap_objects.clear();
        self.heap_objects.shrink_to_fit();
        self.heap_refs.clear();
        self.heap_refs.shrink_to_fit();
        self.samples.clear();
        self.samples.shrink_to_fit();
        self.sched_slice_ts_samples.clear();
        self.sched_slice_ts_samples.shrink_to_fit();
        self.db.conn.flush_prepared_statement_cache();
        let _ = self.db.conn.execute_batch("PRAGMA shrink_memory;");
        purge_allocator_pages();

        // Build lean covering B-Tree indexes one by one with disk temp store (zero R-Tree/parent index!).
        create_secondary_indexes(&self.db.conn)?;

        // Back-patch early-flushed slices on relinked thread tracks using `idx_slice_track_ts`.
        if !relink_tracks.is_empty() {
            let tx = self.db.conn.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "UPDATE slice SET upid = ?1 WHERE track_id = ?2 AND upid = 0",
                )?;
                for (new_upid, tid) in relink_tracks {
                    let _ = stmt.execute(params![new_upid, tid]);
                }
            }
            tx.commit()?;
        }

        if skipped_orphans > 0 {
            log::info!("Skipped {skipped_orphans} zero-event orphan processes during insert");
        }

        // Compute cluster-anchored bounds eliminating stray low/epoch outliers.
        let (tbl_min, tbl_max) = compute_cluster_anchored_bounds(&self.db.conn, sampled_anchor);
        let mut start_ts = tbl_min;
        let mut end_ts = tbl_max;
        if start_ts == 0 && end_ts == 0 {
            if self.min_ts != i64::MAX && self.max_ts != i64::MIN && self.max_ts >= self.min_ts {
                start_ts = self.min_ts;
                end_ts = self.max_ts;
            }
        }
        if end_ts < start_ts {
            end_ts = start_ts;
        }
        let max_slice_dur = self
            .max_slice_dur
            .clamp(1_000_000, MAX_SLICE_LOOKBACK_CAP_NS);
        let dur_sec = (end_ts - start_ts).max(0) as f64 / 1_000_000_000.0;
        log::info!(
            "bounds={start_ts}..{end_ts} (dur={dur_sec:.2}s) max_slice_dur={max_slice_dur}ns counters_coalesced={}",
            self.counters_coalesced
        );

        {
            let tx = self.db.conn.transaction()?;
            tx.execute("DELETE FROM trace_bounds", [])?;
            tx.execute(
                "INSERT INTO trace_bounds(start_ts, end_ts) VALUES (?1, ?2)",
                params![start_ts, end_ts],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('format', ?1)",
                params![format_label],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('base_format', ?1)",
                params![format.as_str()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('ingestion_mode', ?1)",
                params![ingestion_mode],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('packets_decoded', ?1)",
                params![packets_decoded.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('compressed_packets', ?1)",
                params![compressed_packets.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('file_size_bytes', ?1)",
                params![file_size_bytes.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('packets_lost', ?1)",
                params![packets_lost.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('page_size', ?1)",
                params![self.budget.page_size.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('max_slice_dur', ?1)",
                params![max_slice_dur.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO trace_metadata(key, value) VALUES ('counters_coalesced', ?1)",
                params![self.counters_coalesced.to_string()],
            )?;
            tx.commit()?;
            self.db.start_ts_ns = start_ts;
            self.db.end_ts_ns = end_ts;
        }

        // Release EXCLUSIVE lock cleanly, close the ingest writer Connection completely,
        // and reopen the session DB strictly READ_ONLY so unlimited concurrent readers
        // (viewport, async_bug_scan, export, sql) run with ZERO SQLITE_BUSY errors.
        let _ = self.db.conn.execute_batch(
            "PRAGMA locking_mode = NORMAL;
             PRAGMA journal_mode = DELETE;
             PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -2048;
             PRAGMA shrink_memory;",
        );
        let _ = self
            .db
            .conn
            .query_row("SELECT 1 FROM trace_bounds LIMIT 1", [], |r| r.get::<_, i64>(0));
        self.db.conn.flush_prepared_statement_cache();

        let db_path = self.db.db_path.clone();
        let ro_start = self.db.start_ts_ns;
        let ro_end = self.db.end_ts_ns;
        if let Ok(placeholder) = Connection::open_in_memory() {
            let writer_conn = std::mem::replace(&mut self.db.conn, placeholder);
            drop(writer_conn);
            purge_allocator_pages();
            let ro_conn = Connection::open_with_flags(
                &db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            ro_conn.execute_batch(
                "PRAGMA query_only = ON;
                 PRAGMA cache_size = -2048;
                 PRAGMA temp_store = FILE;
                 PRAGMA mmap_size = 0;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA shrink_memory;",
            )?;
            register_custom_functions(&ro_conn, ro_start, ro_end)?;
            self.db.conn = ro_conn;
        } else {
            let _ = self.db.conn.execute_batch("PRAGMA shrink_memory;");
            register_custom_functions(&self.db.conn, ro_start, ro_end)?;
        }
        let _ = self.db.conn.execute_batch("PRAGMA shrink_memory;");
        purge_allocator_pages();

        let count = |table: &str| -> i64 {
            self.db
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap_or(0)
        };

        let dur_ms = (self.db.end_ts_ns - self.db.start_ts_ns).max(0) as f64 / 1_000_000.0;

        Ok(TraceSummary {
            format: format_label.to_string(),
            file_size_bytes,
            start_ts_ns: self.db.start_ts_ns,
            end_ts_ns: self.db.end_ts_ns,
            duration_ms: dur_ms,
            process_count: count("process"),
            thread_count: count("thread"),
            track_count: count("track"),
            slice_count: count("slice"),
            sched_count: count("sched"),
            counter_count: count("counter"),
            log_count: count("android_logs"),
            frame_count: count("frame_timeline"),
            binder_count: count("binder_txns"),
            heap_object_count: count("heap_graph_object"),
            callstack_sample_count: count("callstack_sample"),
            packets_lost,
        })
    }
}
