//! Token-budgeted diagnostic trace bundler compressing even 500 MB+ `.perfetto-trace`
//! databases into dense prompt packets (Compact 8K / Balanced 24K / Deep 64K / Ultra 128K).

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::models::{AnalysisReport, EngineResult, TraceSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextBudget {
    Compact8K,
    Balanced24K,
    Deep64K,
    Ultra128K,
}

impl Default for ContextBudget {
    fn default() -> Self {
        Self::Balanced24K
    }
}

impl ContextBudget {
    /// Approximate UTF-8 character budget (~4 chars/token) leaving headroom for system prompt & output.
    pub fn char_limit(self) -> usize {
        match self {
            Self::Compact8K => 28_000,
            Self::Balanced24K => 88_000,
            Self::Deep64K => 240_000,
            Self::Ultra128K => 480_000,
        }
    }

    pub fn section_limits(self) -> (usize, usize, usize, usize) {
        // (max_bugs, max_jank_frames, max_binders, max_logs)
        match self {
            Self::Compact8K => (20, 12, 10, 15),
            Self::Balanced24K => (45, 25, 20, 35),
            Self::Deep64K => (100, 60, 40, 80),
            Self::Ultra128K => (200, 120, 80, 160),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisMode {
    FullAudit,
    ExplainSlice,
    ExplainArea,
    ExplainFlamegraph,
    NaturalLanguageToSql,
    SecondOpinion,
}

impl Default for AnalysisMode {
    fn default() -> Self {
        Self::FullAudit
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FocusTarget {
    #[serde(default)]
    pub slice_id: Option<i64>,
    #[serde(default)]
    pub ts_start_ns: Option<i64>,
    #[serde(default)]
    pub ts_end_ns: Option<i64>,
    #[serde(default)]
    pub target_upid: Option<i64>,
    #[serde(default)]
    pub flamegraph_hotspot: Option<String>,
    #[serde(default)]
    pub user_question: Option<String>,
}

/// Generates system instruction tailored to the selected AI debugging mode.
pub fn system_prompt_for_mode(mode: &AnalysisMode) -> &'static str {
    match mode {
        AnalysisMode::NaturalLanguageToSql => {
            "You are a PerfettoSQL expert for Android 17 traces inside PT bug finder. \
             Output ONLY one valid read-only SQLite/PerfettoSQL query (no markdown prose) against these tables: \
             process(upid,pid,ppid,uid,name,cmdline), thread(utid,tid,upid,name,is_main_thread), \
             track(id,name,track_type,upid,utid,parent_id,unit), \
             slice(id,track_id,ts,dur,depth,name,category,arg_set_id,parent_id,utid,upid,self_dur), \
             slice_rtree(id,ts_start,ts_end), sched(ts,dur,cpu,utid,end_state,prio), \
             thread_state(ts,dur,utid,cpu,state,io_wait,blocked_function,waker_utid), \
             counter(ts,track_id,value,arg_set_id), args(arg_set_id,key,value_type,int_value,real_value,string_value), \
             flow(flow_id,slice_out,slice_in), android_logs(ts,upid,utid,pid,tid,prio,tag,msg), \
             frame_timeline(ts,dur,upid,pid,layer_name,display_frame_token,surface_frame_token,is_expected,is_display_frame,present_type,jank_type,jank_label,on_time_finish,gpu_composition), \
             binder_txns(debug_id,ts,dur,client_utid,client_upid,server_pid,server_tid,code,flags,is_reply,interface_name), \
             heap_graph_object(upid,graph_object_id,class_name,self_size,root_type), \
             callstack_sample(ts,upid,utid,source_type,callstack_key,self_count,self_bytes). \
             Custom SQL functions available: TRACE_START(), TRACE_END(), DUR_MS(ns), TS_REL_MS(ns), EXTRACT_ARG(arg_set_id, key)."
        }
        AnalysisMode::ExplainSlice => {
            "You are a Principal Android Performance Engineer. Explain the selected Perfetto slice, its exact latency breakdown, overlapping thread states/binder/logcat clues, root cause, and concrete Kotlin/Compose/C++/Rust/SQLite/Vulkan fixes with zero fluff."
        }
        AnalysisMode::ExplainArea => {
            "You are a Principal Android Performance Engineer. Analyze the selected trace time range, diagnose every stall/jank/contention/I/O/memory signal inside it, and give prioritized code-level fixes."
        }
        AnalysisMode::ExplainFlamegraph => {
            "You are a Principal Android Performance Engineer. Diagnose the provided flamegraph/heap-dominator hotspot, explain why it dominates CPU or retained heap, and provide concrete refactoring fixes."
        }
        AnalysisMode::FullAudit | AnalysisMode::SecondOpinion => {
            "You are a Principal Android 17 Systems, Kotlin/Compose, C++20/Vulkan, and Rust Performance Engineer. \
             Analyze the compressed `.perfetto-trace` diagnostic packet and produce: \
             1) Executive verdict & App Health Score critique, \
             2) Ranked root causes referencing exact timestamps, durations, thread names, binder targets, and logcat errors, \
             3) Drop-in Kotlin/Compose/SQLite/Binder/C++/Rust code fixes, \
             4) Prioritized High-Impact Optimization Checklist."
        }
    }
}

/// Builds a compressed, token-budgeted diagnostic prompt string from the active trace DB.
pub fn build_diagnostic_context(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    budget: ContextBudget,
    mode: &AnalysisMode,
    focus: &FocusTarget,
) -> EngineResult<String> {
    let char_limit = budget.char_limit();
    let (max_bugs, max_jank, max_binders, max_logs) = budget.section_limits();
    let mut out = String::with_capacity(char_limit.min(32_768));

    out.push_str("# PT bug finder — Diagnostic Trace Context\n");
    if let Some(s) = summary {
        out.push_str(&format!(
            "- Format: `{}` | File: {:.1} MB | Duration: {:.2} ms | Slices: {} | Sched: {} | Logs: {} | Frames: {} | Binders: {} | Heap Objs: {} | Lost Packets: {}\n",
            s.format,
            s.file_size_bytes as f64 / (1024.0 * 1024.0),
            s.duration_ms,
            s.slice_count,
            s.sched_count,
            s.log_count,
            s.frame_count,
            s.binder_count,
            s.heap_object_count,
            s.packets_lost
        ));
    }
    out.push_str(&format!(
        "- **App Health Score**: {}/100 (Critical: {}, High: {}, Medium: {}, Low: {}, Total: {})\n\n",
        report.health_score,
        report.critical_count,
        report.high_count,
        report.medium_count,
        report.low_count,
        report.total_findings
    ));

    if let Some(ref q) = focus.user_question {
        if !q.trim().is_empty() {
            out.push_str("## User Question\n");
            out.push_str(q.trim());
            out.push_str("\n\n");
        }
    }

    // Selected focus details (slice / area / flamegraph hotspot).
    if matches!(mode, AnalysisMode::ExplainSlice) {
        if let Some(sid) = focus.slice_id {
            append_slice_focus(conn, sid, &mut out)?;
        }
    }
    if let Some(ref hs) = focus.flamegraph_hotspot {
        if !hs.trim().is_empty() {
            out.push_str("## Flamegraph Hotspot Focus\n");
            out.push_str(hs.trim());
            out.push_str("\n\n");
        }
    }
    if let (Some(t0), Some(t1)) = (focus.ts_start_ns, focus.ts_end_ns) {
        out.push_str(&format!(
            "## Focused Time Range\nStart: {} ns | End: {} ns | Span: {:.2} ms\n\n",
            t0,
            t1,
            (t1 - t0).max(0) as f64 / 1_000_000.0
        ));
    }

    // Ranked deterministic bug findings.
    out.push_str("## Detected Bugs & Bottlenecks\n");
    for f in report.findings.iter().take(max_bugs) {
        if out.len() >= char_limit.saturating_sub(2_000) {
            break;
        }
        let dur_ms = f.dur_ns as f64 / 1_000_000.0;
        out.push_str(&format!(
            "- [{}][{}] {} | {} (tid={}) | ts={}ns dur={:.2}ms\n  Evidence: {}\n  Root cause: {}\n  Fix: {}\n",
            f.id,
            f.severity.as_str(),
            f.title,
            f.thread_name,
            f.tid,
            f.ts_ns,
            dur_ms,
            f.evidence_summary,
            f.root_cause,
            f.improvement_action
        ));
    }
    out.push('\n');

    // Worst janky frames (8.3ms / 16.6ms).
    if out.len() < char_limit.saturating_sub(1_500) {
        out.push_str("## Worst Janky Frames (FrameTimeline)\n");
        let mut stmt = conn.prepare(
            "SELECT ts, dur, layer_name, jank_label, present_type
             FROM frame_timeline
             WHERE is_expected = 0 AND jank_type != 0
             ORDER BY dur DESC LIMIT ?1",
        )?;
        let mut rows = stmt.query(params![max_jank as i64])?;
        while let Some(r) = rows.next()? {
            if out.len() >= char_limit.saturating_sub(1_200) {
                break;
            }
            let ts: i64 = r.get(0)?;
            let dur: i64 = r.get(1)?;
            let layer: String = r.get(2)?;
            let jank: String = r.get(3)?;
            let ptype: String = r.get(4)?;
            out.push_str(&format!(
                "- ts={}ns dur={:.2}ms layer='{}' jank={} present={}\n",
                ts,
                dur as f64 / 1_000_000.0,
                layer,
                jank,
                ptype
            ));
        }
        out.push('\n');
    }

    // Slow main-thread sync Binder IPC.
    if out.len() < char_limit.saturating_sub(1_200) {
        out.push_str("## Main-Thread Sync Binder IPC\n");
        let mut stmt = conn.prepare(
            "SELECT b.ts, b.dur, b.interface_name, b.server_pid, t.name
             FROM binder_txns b
             JOIN thread t ON t.utid = b.client_utid
             WHERE t.is_main_thread = 1 AND b.is_reply = 0 AND b.dur >= 4000000
             ORDER BY b.dur DESC LIMIT ?1",
        )?;
        let mut rows = stmt.query(params![max_binders as i64])?;
        while let Some(r) = rows.next()? {
            if out.len() >= char_limit.saturating_sub(1_000) {
                break;
            }
            let ts: i64 = r.get(0)?;
            let dur: i64 = r.get(1)?;
            let iface: String = r.get(2)?;
            let spid: i32 = r.get(3)?;
            let tname: String = r.get(4)?;
            out.push_str(&format!(
                "- ts={}ns dur={:.2}ms thread='{}' iface={} server_pid={}\n",
                ts,
                dur as f64 / 1_000_000.0,
                tname,
                iface,
                spid
            ));
        }
        out.push('\n');
    }

    // Correlated embedded Android logcat errors/crashes.
    if out.len() < char_limit.saturating_sub(800) {
        out.push_str("## Correlated Android Logcat Errors\n");
        let mut stmt = conn.prepare(
            "SELECT ts, prio, tag, msg FROM android_logs
             WHERE prio >= 5 OR msg LIKE '%FATAL%' OR msg LIKE '%ANR%' OR msg LIKE '%StrictMode%' OR msg LIKE '%Skipped %'
             ORDER BY ts ASC LIMIT ?1",
        )?;
        let mut rows = stmt.query(params![max_logs as i64])?;
        while let Some(r) = rows.next()? {
            if out.len() >= char_limit.saturating_sub(256) {
                break;
            }
            let ts: i64 = r.get(0)?;
            let prio: i32 = r.get(1)?;
            let tag: String = r.get(2)?;
            let msg: String = r.get(3)?;
            let snippet: String = msg.chars().take(200).collect();
            out.push_str(&format!("- ts={ts}ns prio={prio} [{tag}] {snippet}\n"));
        }
    }

    if out.len() > char_limit {
        let mut cut = char_limit;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n... [truncated to stay within selected token budget]\n");
    }

    Ok(out)
}

fn append_slice_focus(conn: &Connection, slice_id: i64, out: &mut String) -> EngineResult<()> {
    let row: Result<(String, String, i64, i64, i64, String, i32), _> = conn.query_row(
        "SELECT s.name, s.category, s.ts, s.dur, s.self_dur, COALESCE(t.name, ''), COALESCE(t.tid, 0)
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE s.id = ?1",
        params![slice_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    );
    if let Ok((name, cat, ts, dur, self_dur, tname, tid)) = row {
        out.push_str(&format!(
            "## Selected Slice Details\n- id={slice_id} name='{name}' category='{cat}' thread='{tname}' (tid={tid}) ts={ts}ns dur={:.2}ms self={:.2}ms\n\n",
            dur as f64 / 1_000_000.0,
            self_dur as f64 / 1_000_000.0
        ));
    }
    Ok(())
}
