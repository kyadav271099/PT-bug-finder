//! Tuned WAL SQLite + R-Tree PerfettoSQL storage engine with dynamic runtime memory caps.

use std::path::{Path, PathBuf};

use ahash::AHashMap;
use rusqlite::functions::FunctionFlags;
use rusqlite::{params, Connection};

use crate::models::{
    AndroidLogRecord, ArgRecord, BinderTxnRecord, CallstackSampleRecord, CounterRecord,
    EngineResult, FlowRecord, FrameTimelineRecord, HeapGraphObjectRecord,
    HeapGraphReferenceRecord, ProcessRecord, RuntimeMemoryBudget, SchedRecord, SliceRecord,
    StringArena, ThreadRecord, ThreadStateRecord, TraceFormat, TraceSummary,
};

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
        // Clean prior WAL/SHM artifacts so we start with zero stale pages.
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(cache_dir.join("pt_active_trace.db-wal"));
        let _ = std::fs::remove_file(cache_dir.join("pt_active_trace.db-shm"));

        let conn = Connection::open(&db_path)?;
        let sql_page = budget.page_size.clamp(512, 65536);
        let pragmas = format!(
            "PRAGMA page_size = {sql_page};
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = {};
             PRAGMA mmap_size = {};
             PRAGMA foreign_keys = OFF;
             PRAGMA busy_timeout = 5000;",
            budget.sqlite_cache_kb, budget.sqlite_mmap_bytes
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

    /// Lightweight cache shrink suitable for `TRIM_MEMORY_UI_HIDDEN` (`level <= 20`).
    /// Never invalidates open trace handles, metadata, or track tables.
    pub fn shrink_memory(&self) {
        let _ = self.conn.execute_batch("PRAGMA shrink_memory;");
    }

    /// Deeper cache release suitable for `TRIM_MEMORY_BACKGROUND` and higher (`level >= 40`).
    /// Still preserves open trace handles, metadata, and track tables cleanly.
    pub fn trim_background_caches(&self) {
        let _ = self
            .conn
            .execute_batch("PRAGMA shrink_memory; PRAGMA wal_checkpoint(PASSIVE);");
    }

    pub fn begin_ingest(&mut self, budget: RuntimeMemoryBudget) -> EngineResult<IngestSink<'_>> {
        self.conn.execute_batch("PRAGMA synchronous = OFF;")?;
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
            thread_track_map: AHashMap::new(),
            counter_track_map: AHashMap::new(),
            async_track_map: AHashMap::new(),
            processes: Vec::new(),
            threads: Vec::new(),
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
            slices_flushed: 0,
            scheds_flushed: 0,
        })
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
        "PRAGMA cache_size = {};
         PRAGMA mmap_size = {};
         PRAGMA busy_timeout = 5000;",
        budget.sqlite_cache_kb / 2,
        budget.sqlite_mmap_bytes / 2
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
            cmdline TEXT NOT NULL DEFAULT ''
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
            self_dur INTEGER NOT NULL DEFAULT 0
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS slice_rtree USING rtree(
            id,
            ts_start,
            ts_end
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
            gpu_composition INTEGER NOT NULL DEFAULT 0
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
    conn.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS idx_slice_track_ts ON slice(track_id, ts);
        CREATE INDEX IF NOT EXISTS idx_slice_utid_ts ON slice(utid, ts);
        CREATE INDEX IF NOT EXISTS idx_slice_upid_dur ON slice(upid, dur DESC);
        CREATE INDEX IF NOT EXISTS idx_slice_name ON slice(name);
        CREATE INDEX IF NOT EXISTS idx_sched_cpu_ts ON sched(cpu, ts);
        CREATE INDEX IF NOT EXISTS idx_sched_utid_ts ON sched(utid, ts);
        CREATE INDEX IF NOT EXISTS idx_tstate_utid_ts ON thread_state(utid, ts);
        CREATE INDEX IF NOT EXISTS idx_counter_track_ts ON counter(track_id, ts);
        CREATE INDEX IF NOT EXISTS idx_args_set_key ON args(arg_set_id, key);
        CREATE INDEX IF NOT EXISTS idx_logs_ts ON android_logs(ts);
        CREATE INDEX IF NOT EXISTS idx_frame_ts_upid ON frame_timeline(ts, upid);
        CREATE INDEX IF NOT EXISTS idx_binder_client_ts ON binder_txns(client_utid, ts);
        CREATE INDEX IF NOT EXISTS idx_heap_obj_upid ON heap_graph_object(upid, graph_object_id);
        CREATE INDEX IF NOT EXISTS idx_heap_ref_owner ON heap_graph_reference(upid, owner_object_id);
        ",
    )?;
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
    // EXTRACT_ARG(arg_set_id, key) — returns stringified arg value for the matching arg_set_id & key.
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

/// Queries accurate `(min_ts, max_ts)` across every populated trace table so camera bounds
/// are never `(0, 0)` when a trace contains only `sched`, `counter`, `android_logs`, etc.
pub fn query_table_bounds(conn: &Connection) -> (i64, i64) {
    let mut min_ts = i64::MAX;
    let mut max_ts = i64::MIN;

    let mut fold = |sql: &str| {
        if let Ok((lo, hi)) = conn.query_row(sql, [], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
        }) {
            if let Some(v) = lo {
                if v < min_ts {
                    min_ts = v;
                }
            }
            if let Some(v) = hi {
                if v > max_ts {
                    max_ts = v;
                }
            }
        }
    };

    fold("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM slice");
    fold("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM sched");
    fold("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM thread_state");
    fold("SELECT MIN(ts), MAX(ts) FROM counter");
    fold("SELECT MIN(ts), MAX(ts) FROM android_logs");
    fold("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM frame_timeline");
    fold("SELECT MIN(ts), MAX(ts + MAX(dur, 0)) FROM binder_txns");
    fold("SELECT MIN(ts), MAX(ts) FROM callstack_sample");

    if min_ts == i64::MAX {
        (0, 0)
    } else if max_ts < min_ts {
        (min_ts, min_ts)
    } else {
        (min_ts, max_ts)
    }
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
    thread_track_map: AHashMap<i64, i64>,
    counter_track_map: AHashMap<(Option<i64>, Option<i64>, String), i64>,
    async_track_map: AHashMap<(Option<i64>, String), i64>,
    processes: Vec<ProcessRecord>,
    threads: Vec<ThreadRecord>,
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
    pub slices_flushed: u64,
    pub scheds_flushed: u64,
}

impl<'a> IngestSink<'a> {
    #[inline]
    pub fn observe_ts(&mut self, ts: i64) {
        if ts < self.min_ts {
            self.min_ts = ts;
        }
        if ts > self.max_ts {
            self.max_ts = ts;
        }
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

    pub fn ensure_process(&mut self, pid: i32, name: &str, cmdline: &str) -> i64 {
        if let Some(&upid) = self.pid_to_upid.get(&pid) {
            if !name.is_empty() {
                self.update_process_name(upid, name);
            }
            return upid;
        }
        let upid = self.next_upid;
        self.next_upid += 1;
        self.pid_to_upid.insert(pid, upid);
        self.processes.push(ProcessRecord {
            upid,
            pid,
            ppid: 0,
            uid: 0,
            name: if name.is_empty() {
                format!("pid_{pid}")
            } else {
                name.to_string()
            },
            cmdline: cmdline.to_string(),
        });
        upid
    }

    pub fn update_process_name(&mut self, upid: i64, name: &str) {
        if let Some(p) = self.processes.get_mut((upid - 1) as usize) {
            if p.name.starts_with("pid_") || p.name.is_empty() {
                p.name = name.to_string();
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
        if let Some(p) = self.processes.get_mut((upid - 1) as usize) {
            if ppid > 0 {
                p.ppid = ppid;
            }
            if uid > 0 {
                p.uid = uid;
            }
            if !name.is_empty() {
                p.name = name.to_string();
            }
            if !cmdline.is_empty() {
                p.cmdline = cmdline.to_string();
            }
        }
    }

    pub fn ensure_thread(&mut self, tid: i32, upid: i64, name: &str) -> i64 {
        if let Some(&utid) = self.tid_to_utid.get(&tid) {
            if !name.is_empty() {
                self.update_thread_name(utid, name);
            }
            return utid;
        }
        let utid = self.next_utid;
        self.next_utid += 1;
        self.tid_to_utid.insert(tid, utid);
        let pid = self
            .processes
            .get((upid - 1) as usize)
            .map(|p| p.pid)
            .unwrap_or(tid);
        self.threads.push(ThreadRecord {
            utid,
            tid,
            upid,
            name: if name.is_empty() {
                format!("tid_{tid}")
            } else {
                name.to_string()
            },
            is_main_thread: tid == pid,
        });
        utid
    }

    pub fn update_thread_name(&mut self, utid: i64, name: &str) {
        if let Some(t) = self.threads.get_mut((utid - 1) as usize) {
            if !name.is_empty() && (t.name.starts_with("tid_") || t.name.is_empty()) {
                t.name = name.to_string();
            }
        }
    }

    pub fn ensure_thread_track(&mut self, utid: i64, upid: i64, name: &str) -> i64 {
        if let Some(&id) = self.thread_track_map.get(&utid) {
            return id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.thread_track_map.insert(utid, id);
        let tname = if name.is_empty() {
            self.threads
                .get((utid - 1) as usize)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| format!("Thread {utid}"))
        } else {
            name.to_string()
        };
        self.tracks.push(crate::models::TrackRecord {
            id,
            name: tname,
            track_type: String::from("thread"),
            upid: Some(upid),
            utid: Some(utid),
            parent_id: None,
            unit: String::new(),
        });
        id
    }

    pub fn ensure_counter_track(
        &mut self,
        name: &str,
        upid: Option<i64>,
        utid: Option<i64>,
        unit: &str,
    ) -> i64 {
        let key = (upid, utid, name.to_string());
        if let Some(&id) = self.counter_track_map.get(&key) {
            return id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.counter_track_map.insert(key, id);
        self.tracks.push(crate::models::TrackRecord {
            id,
            name: name.to_string(),
            track_type: String::from("counter"),
            upid,
            utid,
            parent_id: None,
            unit: unit.to_string(),
        });
        id
    }

    pub fn ensure_async_track(&mut self, name: &str, upid: Option<i64>) -> i64 {
        let key = (upid, name.to_string());
        if let Some(&id) = self.async_track_map.get(&key) {
            return id;
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.async_track_map.insert(key, id);
        self.tracks.push(crate::models::TrackRecord {
            id,
            name: name.to_string(),
            track_type: String::from("async"),
            upid,
            utid: None,
            parent_id: None,
            unit: String::new(),
        });
        id
    }

    #[inline]
    pub fn push_slice(&mut self, rec: SliceRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        self.slices.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_sched(&mut self, rec: SchedRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        self.scheds.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_thread_state(&mut self, rec: ThreadStateRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
        }
        self.thread_states.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_counter(&mut self, rec: CounterRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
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
        Ok(())
    }

    #[inline]
    pub fn push_log(&mut self, rec: AndroidLogRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        self.logs.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_frame(&mut self, rec: FrameTimelineRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
        if rec.dur > 0 {
            self.observe_ts(rec.ts.saturating_add(rec.dur));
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
        self.binders.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_heap_object(&mut self, rec: HeapGraphObjectRecord) -> EngineResult<()> {
        self.heap_objects.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_heap_ref(&mut self, rec: HeapGraphReferenceRecord) -> EngineResult<()> {
        self.heap_refs.push(rec);
        self.flush_if_needed()
    }

    #[inline]
    pub fn push_callstack_sample(&mut self, rec: CallstackSampleRecord) -> EngineResult<()> {
        self.observe_ts(rec.ts);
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

    pub fn flush_all(&mut self) -> EngineResult<()> {
        let tx = self.db.conn.transaction()?;

        if !self.slices.is_empty() {
            let flushed = self.slices.len() as u64;
            let mut stmt_s = tx.prepare_cached(
                "INSERT INTO slice(id, track_id, ts, dur, depth, name, category, arg_set_id, parent_id, utid, upid, self_dur)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            let mut stmt_r = tx.prepare_cached(
                "INSERT INTO slice_rtree(id, ts_start, ts_end) VALUES (?1, ?2, ?3)",
            )?;
            for s in self.slices.drain(..) {
                let name = self.arena.resolve(s.name_id);
                let cat = self.arena.resolve(s.category_id);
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
                    s.upid,
                    s.self_dur
                ])?;
                let end_ts = s.ts.saturating_add(s.dur.max(0));
                stmt_r.execute(params![s.id, s.ts as f64, end_ts as f64])?;
            }
            self.slices_flushed = self.slices_flushed.saturating_add(flushed);
        }

        if !self.scheds.is_empty() {
            let flushed = self.scheds.len() as u64;
            let mut stmt = tx.prepare_cached(
                "INSERT INTO sched(ts, dur, cpu, utid, end_state, prio) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for r in self.scheds.drain(..) {
                let state = self.arena.resolve(r.end_state_id);
                stmt.execute(params![r.ts, r.dur, r.cpu, r.utid, state, r.prio])?;
            }
            self.scheds_flushed = self.scheds_flushed.saturating_add(flushed);
        }

        if !self.thread_states.is_empty() {
            let mut stmt = tx.prepare_cached(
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
        }

        if !self.counters.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO counter(ts, track_id, value, arg_set_id) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for r in self.counters.drain(..) {
                stmt.execute(params![r.ts, r.track_id, r.value, r.arg_set_id])?;
            }
        }

        if !self.args.is_empty() {
            let mut stmt = tx.prepare_cached(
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
        }

        if !self.flows.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO flow(flow_id, slice_out, slice_in) VALUES (?1, ?2, ?3)",
            )?;
            for r in self.flows.drain(..) {
                stmt.execute(params![r.flow_id, r.slice_out, r.slice_in])?;
            }
        }

        if !self.logs.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO android_logs(ts, upid, utid, pid, tid, prio, tag, msg)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for r in self.logs.drain(..) {
                stmt.execute(params![
                    r.ts, r.upid, r.utid, r.pid, r.tid, r.prio, r.tag, r.msg
                ])?;
            }
        }

        if !self.frames.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO frame_timeline(ts, dur, upid, pid, layer_name, display_frame_token, surface_frame_token, is_expected, is_display_frame, present_type, jank_type, jank_label, on_time_finish, gpu_composition)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            for r in self.frames.drain(..) {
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
                    r.jank_label,
                    if r.on_time_finish { 1 } else { 0 },
                    if r.gpu_composition { 1 } else { 0 },
                ])?;
            }
        }

        if !self.binders.is_empty() {
            let mut stmt = tx.prepare_cached(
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
        }

        if !self.heap_objects.is_empty() {
            let mut stmt = tx.prepare_cached(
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
        }

        if !self.heap_refs.is_empty() {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO heap_graph_reference(upid, owner_object_id, owned_object_id, field_name)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for r in self.heap_refs.drain(..) {
                let fname = self.arena.resolve(r.field_name_id);
                stmt.execute(params![r.upid, r.owner_object_id, r.owned_object_id, fname])?;
            }
        }

        if !self.samples.is_empty() {
            let mut stmt = tx.prepare_cached(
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
        }

        tx.commit()?;
        Ok(())
    }

    pub fn finalize(
        mut self,
        format: TraceFormat,
        file_size_bytes: u64,
        packets_lost: i64,
    ) -> EngineResult<TraceSummary> {
        self.finalize_with_meta(format, format.as_str(), "unknown", 0, 0, file_size_bytes, packets_lost)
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

        // Commit entity tables first so bounds queries reflect every row.
        {
            let tx = self.db.conn.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT OR REPLACE INTO process(upid, pid, ppid, uid, name, cmdline) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for p in &self.processes {
                    stmt.execute(params![p.upid, p.pid, p.ppid, p.uid, p.name, p.cmdline])?;
                }
            }
            {
                let mut stmt = tx.prepare(
                    "INSERT OR REPLACE INTO thread(utid, tid, upid, name, is_main_thread) VALUES (?1, ?2, ?3, ?4, ?5)",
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

        // Compute bounds across ALL tables AND observed packet timestamps so Vulkan camera
        // never receives (0, 0) when a trace contains only sched/counter/log/frame rows.
        let (tbl_min, tbl_max) = query_table_bounds(&self.db.conn);
        let mut start_ts = i64::MAX;
        let mut end_ts = i64::MIN;
        if self.min_ts != i64::MAX {
            start_ts = start_ts.min(self.min_ts);
        }
        if self.max_ts != i64::MIN {
            end_ts = end_ts.max(self.max_ts);
        }
        if tbl_min != 0 || tbl_max != 0 {
            start_ts = start_ts.min(tbl_min);
            end_ts = end_ts.max(tbl_max);
        }
        if start_ts == i64::MAX {
            start_ts = 0;
        }
        if end_ts == i64::MIN || end_ts < start_ts {
            end_ts = start_ts;
        }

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
            tx.commit()?;
            self.db.start_ts_ns = start_ts;
            self.db.end_ts_ns = end_ts;
        }

        self.arena.clear_and_shrink();
        create_secondary_indexes(&self.db.conn)?;
        self.db
            .conn
            .execute_batch("PRAGMA synchronous = NORMAL; ANALYZE;")?;
        register_custom_functions(&self.db.conn, self.db.start_ts_ns, self.db.end_ts_ns)?;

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
