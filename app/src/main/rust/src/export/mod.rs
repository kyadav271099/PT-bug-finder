//! Copy & Export engine supporting clipboard payloads and streaming POSIX FD writes
//! for AI Fix Prompts, Markdown Engineering Reports, standalone interactive HTML reports,
//! structured JSON bundles, RFC-4180 CSV exports, and trimmed ±2s Bug Context Packs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::unix::io::FromRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use ahash::AHashMap;
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::db::query_max_slice_dur;
use crate::models::{AnalysisReport, EngineError, EngineResult, PivotRequest, TraceSummary};
use crate::query::{compute_pivot, run_sql};

pub const CLIPBOARD_MAX_BYTES: usize = 350_000;
const ENRICHMENT_BUDGET_MS: u64 = 1_000;
const PER_FINDING_BUDGET_MS: u64 = 35;
const MAX_ENRICHED_FINDINGS: usize = 25;
const THREAD_STATE_LOOKBACK_NS: i64 = 30_000_000_000;
const SLICE_ENCLOSING_LOOKBACK_NS: i64 = 15_000_000_000;
pub const CLIPBOARD_TRUNCATION_FOOTER: &str =
    "\n[Truncated for Android clipboard limit — use Save (.txt) for full unlimited report]";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    AiPrompt,
    #[serde(alias = "markdown")]
    MarkdownReport,
    #[serde(alias = "html")]
    HtmlReport,
    #[serde(alias = "json")]
    JsonBundle,
    Csv,
    #[serde(alias = "trimmed_pack")]
    TrimmedContextPack,
    AllAppsBugsTxt,
    SelectedAppBugsTxt,
}

impl ExportFormat {
    pub fn wire_name(&self) -> &'static str {
        match self {
            ExportFormat::AiPrompt => "ai_prompt",
            ExportFormat::MarkdownReport => "markdown_report",
            ExportFormat::HtmlReport => "html_report",
            ExportFormat::JsonBundle => "json_bundle",
            ExportFormat::Csv => "csv",
            ExportFormat::TrimmedContextPack => "trimmed_context_pack",
            ExportFormat::AllAppsBugsTxt => "all_apps_bugs_txt",
            ExportFormat::SelectedAppBugsTxt => "selected_app_bugs_txt",
        }
    }
}

fn default_export_format() -> ExportFormat {
    ExportFormat::SelectedAppBugsTxt
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
    #[serde(default = "default_export_format")]
    pub format: ExportFormat,
    #[serde(default)]
    pub dataset: String, // "bugs" | "sql" | "pivot" | "jank_frames" | "logcat"
    #[serde(default, alias = "sqlQuery", alias = "sql_query")]
    pub sql: Option<String>,
    #[serde(default, alias = "pivot_config")]
    pub pivot_config: Option<PivotRequest>,
    #[serde(default, alias = "ai_diagnosis", alias = "aiText", alias = "ai_text")]
    pub ai_diagnosis: Option<String>,
    #[serde(default, alias = "selected_slice_id")]
    pub selected_slice_id: Option<i64>,
    #[serde(default, alias = "target_upid")]
    pub target_upid: Option<i64>,
    #[serde(default, alias = "include_system")]
    pub include_system: bool,
    #[serde(default, alias = "trace_name")]
    pub trace_name: Option<String>,
    #[serde(default, alias = "focus_ts_start_ns")]
    pub focus_ts_start_ns: Option<i64>,
    #[serde(default, alias = "focus_ts_end_ns")]
    pub focus_ts_end_ns: Option<i64>,
    #[serde(default, alias = "as_markdown")]
    pub as_markdown: bool,
    #[serde(default, alias = "for_clipboard")]
    pub for_clipboard: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub ok: bool,
    pub bytes_written: u64,
    pub finding_count: usize,
    pub format: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// Safely caps a UTF-8 string to `max_bytes` on a clean newline boundary for Android Binder IPC.
pub fn truncate_for_clipboard(payload: String, max_bytes: usize) -> String {
    if payload.len() <= max_bytes {
        return payload;
    }
    let content_budget = max_bytes.saturating_sub(CLIPBOARD_TRUNCATION_FOOTER.len());
    let mut cut = content_budget.min(payload.len());
    while cut > 0 && !payload.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = payload[..cut].rfind('\n') {
        if nl > 0 {
            cut = nl;
        }
    }
    let mut out = String::with_capacity(cut + CLIPBOARD_TRUNCATION_FOOTER.len());
    out.push_str(&payload[..cut]);
    out.push_str(CLIPBOARD_TRUNCATION_FOOTER);
    out
}

fn count_scoped_findings(report: &AnalysisReport, opts: &ExportOptions) -> usize {
    match opts.format {
        ExportFormat::SelectedAppBugsTxt => match opts.target_upid.or(report.target_upid).filter(|&u| u > 0) {
            Some(target) => report.findings.iter().filter(|f| f.upid == Some(target)).count(),
            None => report.findings.len(),
        },
        _ => report.findings.len(),
    }
}

fn render_untruncated_payload(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> EngineResult<String> {
    let mut payload = match opts.format {
        ExportFormat::AiPrompt => render_ai_prompt(summary, report, opts),
        ExportFormat::MarkdownReport => render_markdown_report(summary, report, opts),
        ExportFormat::HtmlReport => render_html_report(summary, report, opts),
        ExportFormat::JsonBundle => render_json_bundle(summary, report, opts)?,
        ExportFormat::Csv => render_csv(conn, report, opts)?,
        ExportFormat::TrimmedContextPack => render_trimmed_context_pack(conn, summary, report, opts)?,
        ExportFormat::AllAppsBugsTxt => render_all_apps_bugs_txt(conn, summary, report, opts),
        ExportFormat::SelectedAppBugsTxt => {
            render_selected_app_bugs_txt(conn, summary, report, opts)
        }
    };
    if payload.trim().is_empty() {
        let trace_name = opts.trace_name.as_deref().unwrap_or("trace.perfetto-trace");
        payload = format!(
            "PT BUG FINDER — DIAGNOSTIC EXPORT\nTrace: {trace_name}\nFormat: {}\nFindings: {}\n",
            opts.format.wire_name(),
            count_scoped_findings(report, opts),
        );
    }
    Ok(payload)
}

/// Generates a clipboard-ready payload string directly in memory.
pub fn generate_copy_payload(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> EngineResult<String> {
    let payload = render_untruncated_payload(conn, summary, report, opts)?;
    if opts.for_clipboard {
        Ok(truncate_for_clipboard(payload, CLIPBOARD_MAX_BYTES))
    } else {
        Ok(payload)
    }
}

fn write_and_sync_file(
    file: File,
    payload: &str,
    opts: &ExportOptions,
    finding_count: usize,
    dest_label: &str,
    dest_path_check: Option<&str>,
    elapsed_ms: u128,
) -> EngineResult<ExportResult> {
    let bytes = payload.as_bytes();
    if bytes.is_empty() {
        return Err(EngineError::Internal("Export generated 0 bytes".into()));
    }
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    writer.write_all(bytes)?;
    writer.flush()?;
    let inner = writer
        .into_inner()
        .map_err(|e| EngineError::Io(e.into_error()))?;
    inner.sync_all()?;

    let mut bytes_written = bytes.len() as u64;
    if let Some(p) = dest_path_check {
        let disk_len = std::fs::metadata(p)?.len();
        if disk_len == 0 {
            return Err(EngineError::Internal(format!(
                "Export file '{p}' flushed as 0 bytes"
            )));
        }
        bytes_written = disk_len;
    }

    let format_name = opts.format.wire_name();
    let target_upid = opts.target_upid.filter(|&u| u > 0);
    log::info!(
        "Exported OK: format={format_name} target_upid={target_upid:?} bytes={bytes_written} findings={finding_count} ms={elapsed_ms} path={dest_label}"
    );
    Ok(ExportResult {
        ok: true,
        bytes_written,
        finding_count,
        format: format_name.to_string(),
        error: None,
    })
}

/// Writes a full, untruncated export report directly to a file path with flush + fsync.
pub fn export_to_path(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
    dest_path: &str,
) -> EngineResult<ExportResult> {
    let started = Instant::now();
    let trimmed = dest_path.trim();
    if trimmed.is_empty() {
        return Err(EngineError::Internal("Destination export path is empty".into()));
    }
    if let Some(parent) = Path::new(trimmed).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let payload = render_untruncated_payload(conn, summary, report, opts)?;
    if payload.is_empty() {
        return Err(EngineError::Internal("Export generated 0 bytes".into()));
    }
    let finding_count = count_scoped_findings(report, opts);
    let file = File::create(trimmed)?;
    write_and_sync_file(
        file,
        &payload,
        opts,
        finding_count,
        trimmed,
        Some(trimmed),
        started.elapsed().as_millis(),
    )
}

/// Streams full, untruncated formatted export output directly to a detached Android SAF file descriptor (`out_fd`).
pub fn export_to_fd(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
    out_fd: i32,
) -> EngineResult<ExportResult> {
    let started = Instant::now();
    if out_fd < 0 {
        return Err(EngineError::InvalidFd(out_fd));
    }
    let payload = render_untruncated_payload(conn, summary, report, opts)?;
    if payload.is_empty() {
        return Err(EngineError::Internal("Export generated 0 bytes".into()));
    }
    let finding_count = count_scoped_findings(report, opts);
    // SAFETY: Caller detached `out_fd` ownership from Android ParcelFileDescriptor.
    let file = unsafe { File::from_raw_fd(out_fd) };
    let fd_label = format!("fd:{out_fd}");
    write_and_sync_file(
        file,
        &payload,
        opts,
        finding_count,
        &fd_label,
        None,
        started.elapsed().as_millis(),
    )
}

fn render_ai_prompt(
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> String {
    let mut out = String::with_capacity(16 * 1024);
    out.push_str("You are a Principal Android Performance Engineer. Fix every bug below found in my `.perfetto-trace` capture.\n\n");
    out.push_str(&format!(
        "App Health Score: {}/100 | Findings: {} (Critical: {}, High: {}, Medium: {}, Low: {})\n",
        report.health_score,
        report.total_findings,
        report.critical_count,
        report.high_count,
        report.medium_count,
        report.low_count
    ));
    if let Some(s) = summary {
        out.push_str(&format!(
            "Trace: format={} size={:.1}MB duration={:.2}ms slices={} frames={} binders={} logs={}\n\n",
            s.format,
            s.file_size_bytes as f64 / (1024.0 * 1024.0),
            s.duration_ms,
            s.slice_count,
            s.frame_count,
            s.binder_count,
            s.log_count
        ));
    }
    out.push_str("## Bugs & Evidence\n");
    for f in report.findings.iter().take(60) {
        out.push_str(&format!(
            "- [{}][{}] {} ({} tid={} ts={}ns dur={:.2}ms)\n  Evidence: {}\n  Root Cause: {}\n  Suggested Fix: {}\n",
            f.id,
            f.severity.as_str(),
            f.title,
            f.thread_name,
            f.tid,
            f.ts_ns,
            f.dur_ns as f64 / 1_000_000.0,
            f.evidence_summary,
            f.root_cause,
            f.improvement_action
        ));
    }
    if let Some(ref ai) = opts.ai_diagnosis {
        if !ai.trim().is_empty() {
            out.push_str("\n## Prior AI Analysis\n");
            out.push_str(ai.trim());
            out.push('\n');
        }
    }
    out.push_str("\nProvide exact, minimal, drop-in Kotlin/Compose/C++/Rust/SQLite code changes ordered by impact.\n");
    out
}

fn render_markdown_report(
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> String {
    let mut out = String::with_capacity(24 * 1024);
    out.push_str("# PT bug finder — Engineering Bug & Improvement Report\n\n");
    out.push_str(&format!(
        "**App Health Score:** `{}/100`  \n**Findings:** {} total (`{} Critical` · `{} High` · `{} Medium` · `{} Low`)\n\n",
        report.health_score,
        report.total_findings,
        report.critical_count,
        report.high_count,
        report.medium_count,
        report.low_count
    ));
    if let Some(s) = summary {
        out.push_str("| Metric | Value |\n|---|---|\n");
        out.push_str(&format!("| Format | `{}` |\n", s.format));
        out.push_str(&format!("| File Size | {:.2} MB |\n", s.file_size_bytes as f64 / (1024.0 * 1024.0)));
        out.push_str(&format!("| Duration | {:.2} ms |\n", s.duration_ms));
        out.push_str(&format!("| Slices / Sched | {} / {} |\n", s.slice_count, s.sched_count));
        out.push_str(&format!("| Frames / Binders / Logs | {} / {} / {} |\n", s.frame_count, s.binder_count, s.log_count));
        out.push_str(&format!("| Lost Packets | {} |\n\n", s.packets_lost));
    }

    out.push_str("## Top Improvements Checklist\n\n");
    for item in &report.top_improvements {
        out.push_str(&format!(
            "- [ ] **#{} [{}]** {} ({} hits, {:.1} ms total) — {}\n",
            item.rank,
            item.priority.as_str(),
            item.title,
            item.finding_count,
            item.total_impact_ms,
            item.action
        ));
    }

    out.push_str("\n## Detailed Findings\n\n");
    out.push_str("| ID | Severity | Category | Title | Thread | Duration (ms) | Root Cause |\n|---|---|---|---|---|---:|---|\n");
    for f in &report.findings {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} (tid {}) | {:.2} | {} |\n",
            f.id,
            f.severity.as_str(),
            f.category.replace('|', "/"),
            f.title.replace('|', "/"),
            f.thread_name.replace('|', "/"),
            f.tid,
            f.dur_ns as f64 / 1_000_000.0,
            f.root_cause.replace('|', "/")
        ));
    }

    if let Some(ref ai) = opts.ai_diagnosis {
        if !ai.trim().is_empty() {
            out.push_str("\n## AI Diagnosis\n\n");
            out.push_str(ai.trim());
            out.push('\n');
        }
    }
    out
}

fn render_html_report(
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> String {
    let mut rows_html = String::with_capacity(report.findings.len() * 256);
    for f in &report.findings {
        let sev = f.severity.as_str();
        let dur_ms = f.dur_ns as f64 / 1_000_000.0;
        rows_html.push_str(&format!(
            "<tr data-sev=\"{sev}\" data-cat=\"{cat}\"><td><code>{id}</code></td><td><span class=\"badge {sev_l}\">{sev}</span></td><td>{cat}</td><td><strong>{title}</strong><div class=\"sub\">{evidence}</div><div class=\"fix\">Fix: {fix}</div></td><td>{thread} ({tid})</td><td class=\"num\">{dur_ms:.2}</td></tr>",
            sev = sev,
            sev_l = sev.to_ascii_lowercase(),
            cat = escape_html(&f.category),
            id = escape_html(&f.id),
            title = escape_html(&f.title),
            evidence = escape_html(&f.evidence_summary),
            fix = escape_html(&f.improvement_action),
            thread = escape_html(&f.thread_name),
            tid = f.tid,
            dur_ms = dur_ms
        ));
    }

    let ai_section = opts
        .ai_diagnosis
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("<section class=\"card\"><h2>AI Diagnosis</h2><pre>{}</pre></section>", escape_html(s)))
        .unwrap_or_default();

    let meta_line = summary
        .map(|s| {
            format!(
                "{} · {:.1} MB · {:.2} ms · {} slices · {} frames · {} binders",
                escape_html(&s.format),
                s.file_size_bytes as f64 / (1024.0 * 1024.0),
                s.duration_ms,
                s.slice_count,
                s.frame_count,
                s.binder_count
            )
        })
        .unwrap_or_default();

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>PT bug finder Report</title>
<style>
  :root {{ color-scheme: dark; --bg:#0e1319; --card:#161e29; --line:#273446; --fg:#e6edf3; --muted:#95a5b8; --cyan:#22d3ee; }}
  body {{ margin:0; padding:24px; background:var(--bg); color:var(--fg); font:14px/1.5 system-ui,-apple-system,sans-serif; }}
  .wrap {{ max-width:1200px; margin:0 auto; }}
  .hero {{ display:flex; flex-wrap:wrap; justify-content:space-between; align-items:center; gap:16px; padding:20px; background:var(--card); border:1px solid var(--line); border-radius:14px; margin-bottom:16px; }}
  .score {{ font-size:32px; font-weight:700; color:var(--cyan); }}
  .meta {{ color:var(--muted); font-size:12px; }}
  .filters {{ display:flex; flex-wrap:wrap; gap:8px; margin-bottom:14px; }}
  button,input {{ background:var(--card); color:var(--fg); border:1px solid var(--line); border-radius:8px; padding:8px 12px; cursor:pointer; }}
  button.active {{ border-color:var(--cyan); color:var(--cyan); }}
  .card {{ background:var(--card); border:1px solid var(--line); border-radius:12px; padding:16px; margin-bottom:16px; overflow-x:auto; }}
  table {{ width:100%; border-collapse:collapse; }}
  th,td {{ text-align:left; padding:10px; border-bottom:1px solid var(--line); vertical-align:top; }}
  .num {{ text-align:right; font-variant-numeric:tabular-nums; }}
  .sub {{ color:var(--muted); font-size:12px; margin-top:4px; }}
  .fix {{ color:#67e8f9; font-size:12px; margin-top:4px; }}
  .badge {{ padding:2px 8px; border-radius:999px; font-size:11px; font-weight:600; }}
  .critical {{ background:#7f1d1d; color:#fecaca; }}
  .high {{ background:#7c2d12; color:#fed7aa; }}
  .medium {{ background:#78350f; color:#fde68a; }}
  .low {{ background:#1e3a5f; color:#bfdbfe; }}
  pre {{ white-space:pre-wrap; word-break:break-word; }}
</style>
</head>
<body>
<div class="wrap">
  <div class="hero">
    <div>
      <h1 style="margin:0 0 4px 0">PT bug finder Report</h1>
      <div class="meta">{meta_line}</div>
    </div>
    <div style="text-align:right">
      <div class="score">{score}/100</div>
      <div class="meta">{total} findings ({crit}C / {high}H / {med}M / {low}L)</div>
    </div>
  </div>
  <div class="filters">
    <button class="active" onclick="setSev('ALL',this)">All</button>
    <button onclick="setSev('Critical',this)">Critical</button>
    <button onclick="setSev('High',this)">High</button>
    <button onclick="setSev('Medium',this)">Medium</button>
    <button onclick="setSev('Low',this)">Low</button>
    <input id="q" placeholder="Filter category/title..." oninput="applyFilters()" />
  </div>
  {ai_section}
  <section class="card">
    <table>
      <thead><tr><th>ID</th><th>Severity</th><th>Category</th><th>Finding &amp; Fix</th><th>Thread</th><th class="num">ms</th></tr></thead>
      <tbody id="rows">{rows_html}</tbody>
    </table>
  </section>
</div>
<script>
let curSev='ALL';
function setSev(s,btn){{curSev=s;document.querySelectorAll('.filters button').forEach(b=>b.classList.remove('active'));btn.classList.add('active');applyFilters();}}
function applyFilters(){{const q=document.getElementById('q').value.toLowerCase();document.querySelectorAll('#rows tr').forEach(tr=>{{const okSev=curSev==='ALL'||tr.dataset.sev===curSev;const okQ=!q||tr.textContent.toLowerCase().includes(q);tr.style.display=(okSev&&okQ)?'':'none';}});}}
</script>
</body>
</html>"#,
        meta_line = meta_line,
        score = report.health_score,
        total = report.total_findings,
        crit = report.critical_count,
        high = report.high_count,
        med = report.medium_count,
        low = report.low_count,
        ai_section = ai_section,
        rows_html = rows_html
    )
}

fn render_json_bundle(
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> EngineResult<String> {
    let val = serde_json::json!({
        "generator": "PT bug finder",
        "summary": summary,
        "report": report,
        "ai_diagnosis": opts.ai_diagnosis,
    });
    Ok(serde_json::to_string_pretty(&val)?)
}

fn render_csv(
    conn: &Connection,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> EngineResult<String> {
    let mut out = String::new();
    match opts.dataset.as_str() {
        "sql" => {
            let sql = opts.sql.as_deref().unwrap_or("SELECT * FROM slice LIMIT 100");
            let res = run_sql(conn, sql, 5000)?;
            out.push_str(&res.columns.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(","));
            out.push('\n');
            for row in res.rows {
                out.push_str(&row.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(","));
                out.push('\n');
            }
        }
        "pivot" => {
            let cfg = opts.pivot_config.clone().unwrap_or(PivotRequest {
                group_by: "slice".into(),
                ts_start: None,
                ts_end: None,
                upid: opts.target_upid,
                track_ids: Vec::new(),
                sort_by: "sum".into(),
                limit: 200,
            });
            let rows = compute_pivot(conn, &cfg)?;
            out.push_str("group_key,count,sum_dur_ms,avg_dur_ms,max_dur_ms,p95_dur_ms,self_time_ms\n");
            for r in rows {
                out.push_str(&format!(
                    "{},{},{:.3},{:.3},{:.3},{:.3},{:.3}\n",
                    csv_cell(&r.group_key),
                    r.count,
                    r.sum_dur_ms,
                    r.avg_dur_ms,
                    r.max_dur_ms,
                    r.p95_dur_ms,
                    r.self_time_ms
                ));
            }
        }
        "jank_frames" => {
            out.push_str("ts_ns,dur_ms,pid,layer_name,jank_label,present_type\n");
            let mut stmt = conn.prepare(
                "SELECT ts, dur, pid, layer_name, jank_label, present_type
                 FROM frame_timeline
                 WHERE is_expected = 0
                   AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)
                   AND ((jank_type & ~2049) != 0 OR present_type = 'DROPPED' OR (present_type = 'LATE' AND dur > 16666667))
                 ORDER BY dur DESC LIMIT 2000",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let ts: i64 = r.get(0)?;
                let dur: i64 = r.get(1)?;
                let pid: i32 = r.get(2)?;
                let layer: String = r.get(3)?;
                let jank: String = r.get(4)?;
                let ptype: String = r.get(5)?;
                out.push_str(&format!(
                    "{},{:.3},{},{},{},{}\n",
                    ts,
                    dur as f64 / 1_000_000.0,
                    pid,
                    csv_cell(&layer),
                    csv_cell(&jank),
                    csv_cell(&ptype)
                ));
            }
        }
        "logcat" => {
            out.push_str("ts_ns,prio,pid,tid,tag,msg\n");
            let mut stmt = conn.prepare(
                "SELECT ts, prio, pid, tid, tag, msg FROM android_logs ORDER BY ts ASC LIMIT 5000",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let ts: i64 = r.get(0)?;
                let prio: i32 = r.get(1)?;
                let pid: i32 = r.get(2)?;
                let tid: i32 = r.get(3)?;
                let tag: String = r.get(4)?;
                let msg: String = r.get(5)?;
                out.push_str(&format!(
                    "{},{},{},{},{},{}\n",
                    ts,
                    prio,
                    pid,
                    tid,
                    csv_cell(&tag),
                    csv_cell(&msg)
                ));
            }
        }
        _ => {
            out.push_str("id,severity,category,title,ts_ns,dur_ms,thread_name,tid,root_cause,improvement_action\n");
            for f in &report.findings {
                out.push_str(&format!(
                    "{},{},{},{},{},{:.3},{},{},{},{}\n",
                    csv_cell(&f.id),
                    csv_cell(f.severity.as_str()),
                    csv_cell(&f.category),
                    csv_cell(&f.title),
                    f.ts_ns,
                    f.dur_ns as f64 / 1_000_000.0,
                    csv_cell(&f.thread_name),
                    f.tid,
                    csv_cell(&f.root_cause),
                    csv_cell(&f.improvement_action)
                ));
            }
        }
    }
    Ok(out)
}

/// Extracts only target app ±2 seconds around detected bugs / selected area.
fn render_trimmed_context_pack(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> EngineResult<String> {
    let pad_ns: i64 = 2_000_000_000;
    let (win_start, win_end) = match (opts.focus_ts_start_ns, opts.focus_ts_end_ns) {
        (Some(a), Some(b)) => (a.saturating_sub(pad_ns), b.saturating_add(pad_ns)),
        _ => match report.findings.first() {
            Some(f) if f.ts_ns > 0 => (
                f.ts_ns.saturating_sub(pad_ns),
                f.ts_ns.saturating_add(f.dur_ns.max(0)).saturating_add(pad_ns),
            ),
            _ => (0, i64::MAX / 2),
        },
    };

    let mut slices = Vec::new();
    {
        let max_slice_dur = query_max_slice_dur(conn);
        let lookback_start = win_start.saturating_sub(max_slice_dur);
        let mut stmt = conn.prepare(
            "SELECT s.id, s.ts, s.dur, s.name, COALESCE(t.name, '')
             FROM slice s
             LEFT JOIN thread t ON t.utid = s.utid
             WHERE s.ts >= ?3 AND s.ts <= ?2 AND (s.ts + s.dur) >= ?1
             ORDER BY s.dur DESC LIMIT 200",
        )?;
        let mut rows = stmt.query(params![win_start, win_end, lookback_start])?;
        while let Some(r) = rows.next()? {
            slices.push(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "ts_ns": r.get::<_, i64>(1)?,
                "dur_ms": r.get::<_, i64>(2)? as f64 / 1_000_000.0,
                "name": r.get::<_, String>(3)?,
                "thread": r.get::<_, String>(4)?,
            }));
        }
    }

    let mut logs = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ts, prio, tag, msg FROM android_logs
             WHERE ts >= ?1 AND ts <= ?2
             ORDER BY ts ASC LIMIT 120",
        )?;
        let mut rows = stmt.query(params![win_start, win_end])?;
        while let Some(r) = rows.next()? {
            logs.push(serde_json::json!({
                "ts_ns": r.get::<_, i64>(0)?,
                "prio": r.get::<_, i32>(1)?,
                "tag": r.get::<_, String>(2)?,
                "msg": r.get::<_, String>(3)?,
            }));
        }
    }

    if opts.as_markdown {
        let mut md = format!(
            "# Trimmed Bug Context Pack (±2 s)\nWindow: `{win_start}` .. `{win_end}` ns | Health: `{}/100`\n\n## Top Slices ({})\n",
            report.health_score,
            slices.len()
        );
        for s in slices.iter().take(40) {
            md.push_str(&format!(
                "- {} ({}) — {:.2} ms\n",
                s["name"].as_str().unwrap_or(""),
                s["thread"].as_str().unwrap_or(""),
                s["dur_ms"].as_f64().unwrap_or(0.0)
            ));
        }
        md.push_str(&format!("\n## Correlated Logcat ({})\n", logs.len()));
        for l in logs.iter().take(40) {
            md.push_str(&format!(
                "- [{}] {}\n",
                l["tag"].as_str().unwrap_or(""),
                l["msg"].as_str().unwrap_or("")
            ));
        }
        return Ok(md);
    }

    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "window_start_ns": win_start,
        "window_end_ns": win_end,
        "summary": summary,
        "health_score": report.health_score,
        "top_findings": report.findings.iter().take(30).collect::<Vec<_>>(),
        "slices": slices,
        "logs": logs,
    }))?)
}

#[derive(Clone)]
struct ProcessExportMeta {
    pid: i32,
    uid: i32,
    pkg: String,
    proc_name: String,
    disp: String,
    is_app: bool,
    is_debuggable: bool,
}

fn load_process_export_meta(conn: &Connection) -> std::collections::HashMap<i64, ProcessExportMeta> {
    let mut map = std::collections::HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT upid, pid, uid, COALESCE(package_name, ''), COALESCE(name, ''), is_android_app, is_debuggable FROM process",
    ) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(upid), Ok(pid), Ok(uid), Ok(pkg), Ok(name), Ok(is_app), Ok(is_dbg)) = (
                    r.get::<_, i64>(0),
                    r.get::<_, i32>(1),
                    r.get::<_, i32>(2),
                    r.get::<_, String>(3),
                    r.get::<_, String>(4),
                    r.get::<_, i32>(5),
                    r.get::<_, i32>(6),
                ) {
                    let disp = if !pkg.is_empty() {
                        pkg.clone()
                    } else if !name.is_empty() {
                        name.clone()
                    } else {
                        format!("pid_{pid}")
                    };
                    map.insert(
                        upid,
                        ProcessExportMeta {
                            pid,
                            uid,
                            pkg,
                            proc_name: name,
                            disp,
                            is_app: is_app != 0,
                            is_debuggable: is_dbg != 0,
                        },
                    );
                }
            }
        };
    }
    map
}

fn fmt_rel_time(ts_ns: i64, base_ts_ns: i64) -> String {
    if ts_ns <= 0 {
        return String::from("+0.000s");
    }
    let delta_s = ts_ns.saturating_sub(base_ts_ns).max(0) as f64 / 1_000_000_000.0;
    format!("+{delta_s:.3}s")
}

fn severity_breakdown(items: &[&crate::models::BugFinding]) -> (usize, usize, usize, usize) {
    let mut c = 0usize;
    let mut h = 0usize;
    let mut m = 0usize;
    let mut l = 0usize;
    for f in items {
        match f.severity {
            crate::models::Severity::Critical => c += 1,
            crate::models::Severity::High => h += 1,
            crate::models::Severity::Medium => m += 1,
            crate::models::Severity::Low => l += 1,
        }
    }
    (c, h, m, l)
}

fn load_thread_meta_for_upid(
    conn: &Connection,
    upid: i64,
) -> HashMap<i32, (String, bool)> {
    let mut map = HashMap::new();
    if upid <= 0 {
        return map;
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT tid, COALESCE(name, ''), is_main_thread FROM thread WHERE upid = ?1 LIMIT 512",
    ) {
        if let Ok(mut rows) = stmt.query(params![upid]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(tid), Ok(name), Ok(is_main)) = (
                    r.get::<_, i32>(0),
                    r.get::<_, String>(1),
                    r.get::<_, i32>(2),
                ) {
                    if tid > 0 {
                        map.insert(tid, (name, is_main != 0));
                    }
                }
            }
        };
    }
    map
}

fn query_app_thread_track_ids(conn: &Connection, upid: i64) -> Vec<i64> {
    let mut ids = Vec::new();
    if upid <= 0 {
        return ids;
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id FROM track WHERE upid = ?1 AND track_type IN ('thread', 'async') LIMIT 256",
    ) {
        if let Ok(mut rows) = stmt.query(params![upid]) {
            while let Ok(Some(r)) = rows.next() {
                if let Ok(id) = r.get::<_, i64>(0) {
                    ids.push(id);
                }
            }
        };
    }
    ids
}

fn query_counter_stats_for_name(conn: &Connection, upid: i64, name: &str) -> (f64, f64, f64) {
    if upid <= 0 {
        return (0.0, 0.0, 0.0);
    }
    let track_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM track WHERE upid = ?1 AND name = ?2 LIMIT 1",
            params![upid, name],
            |r| r.get(0),
        )
        .ok();
    let Some(tid) = track_id else {
        return (0.0, 0.0, 0.0);
    };
    let first_val: f64 = conn
        .query_row(
            "SELECT value FROM counter WHERE track_id = ?1 ORDER BY ts ASC LIMIT 1",
            params![tid],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    let peak_val: f64 = conn
        .query_row(
            "SELECT COALESCE(MAX(value), 0) FROM counter WHERE track_id = ?1",
            params![tid],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    let last_val: f64 = conn
        .query_row(
            "SELECT value FROM counter WHERE track_id = ?1 ORDER BY ts DESC LIMIT 1",
            params![tid],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    (first_val, peak_val, last_val)
}

/// Selects up to `max_count` findings stratified evenly across ALL categories so no single
/// category can monopolize the deep enrichment budget.
fn select_top_enriched_indices(
    items: &[&crate::models::BugFinding],
    max_count: usize,
) -> HashSet<usize> {
    if max_count == 0 || items.is_empty() {
        return HashSet::new();
    }
    if items.len() <= max_count {
        return (0..items.len()).collect();
    }
    let mut by_cat: BTreeMap<&str, Vec<(usize, crate::models::Severity, i64)>> = BTreeMap::new();
    for (i, f) in items.iter().enumerate() {
        by_cat
            .entry(f.category.as_str())
            .or_default()
            .push((i, f.severity, f.dur_ns.max(0)));
    }
    let mut buckets: Vec<Vec<(usize, crate::models::Severity, i64)>> = by_cat
        .into_values()
        .map(|mut list| {
            list.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| a.0.cmp(&b.0))
            });
            list
        })
        .collect();
    // Order category buckets by their highest-severity, longest-duration finding first.
    buckets.sort_by(|a, b| {
        b[0].1
            .cmp(&a[0].1)
            .then_with(|| b[0].2.cmp(&a[0].2))
            .then_with(|| a[0].0.cmp(&b[0].0))
    });

    let mut selected: HashSet<usize> = HashSet::with_capacity(max_count);
    let mut round = 0usize;
    while selected.len() < max_count {
        let mut picked_any = false;
        for bucket in &buckets {
            if let Some(&(idx, _, _)) = bucket.get(round) {
                selected.insert(idx);
                picked_any = true;
                if selected.len() >= max_count {
                    break;
                }
            }
        }
        if !picked_any {
            break;
        }
        round += 1;
    }
    selected
}

/// Automatically picks the top active Android app `upid` when `target_upid` is absent or `<= 0`.
fn resolve_auto_target_upid(
    conn: &Connection,
    proc_meta: &HashMap<i64, ProcessExportMeta>,
    report: &AnalysisReport,
) -> Option<i64> {
    let mut finding_counts: HashMap<i64, usize> = HashMap::new();
    for f in &report.findings {
        if let Some(u) = f.upid.filter(|&u| u > 0) {
            if proc_meta.get(&u).map(|m| m.is_app).unwrap_or(false) {
                *finding_counts.entry(u).or_insert(0) += 1;
            }
        }
    }
    let mut app_upids: Vec<i64> = proc_meta
        .iter()
        .filter_map(|(&u, m)| if u > 0 && m.is_app { Some(u) } else { None })
        .collect();
    if app_upids.is_empty() {
        if let Ok(u) = conn.query_row(
            "SELECT upid FROM process WHERE is_android_app = 1 AND upid > 0 ORDER BY upid ASC LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        ) {
            return Some(u);
        }
        return None;
    }
    app_upids.sort_by(|a, b| {
        let fa = finding_counts.get(a).copied().unwrap_or(0);
        let fb = finding_counts.get(b).copied().unwrap_or(0);
        fb.cmp(&fa).then_with(|| a.cmp(b))
    });
    app_upids.into_iter().next()
}

fn write_app_executive_profile(
    out: &mut String,
    conn: &Connection,
    meta: Option<&ProcessExportMeta>,
    upid: i64,
    trace_name: &str,
    dur_s: f64,
    score: u8,
    items: &[&crate::models::BugFinding],
    app_track_ids: &[i64],
    deadline: Instant,
) -> HashMap<String, (i64, i64, f64, i64)> {
    let mut hotspot_map: HashMap<String, (i64, i64, f64, i64)> = HashMap::new();
    let (crit, high, med, low) = severity_breakdown(items);
    let pkg_label = meta
        .map(|m| {
            if !m.pkg.is_empty() {
                m.pkg.as_str()
            } else {
                m.disp.as_str()
            }
        })
        .unwrap_or("Unknown");
    let proc_name = meta
        .map(|m| {
            if !m.proc_name.is_empty() {
                m.proc_name.as_str()
            } else {
                pkg_label
            }
        })
        .unwrap_or(pkg_label);
    let pid = meta.map(|m| m.pid).unwrap_or(0);
    let uid = meta.map(|m| m.uid).unwrap_or(0);
    let dbg_str = if meta.map(|m| m.is_debuggable).unwrap_or(false) {
        "yes"
    } else {
        "no"
    };

    out.push_str("APP EXECUTIVE PROFILE\n");
    out.push_str("------------------------------------------------------------\n");
    out.push_str(&format!(
        "Package: {pkg_label} | Process: {proc_name} | PID: {pid} | UID: {uid} | Debuggable: {dbg_str}\n"
    ));
    out.push_str(&format!(
        "Trace: {trace_name} | Duration: {dur_s:.2}s | Health Score: {score}/100\n"
    ));
    out.push_str(&format!(
        "Severity Breakdown: {} total (Critical: {crit}, High: {high}, Medium: {med}, Low: {low})\n",
        items.len()
    ));

    if upid <= 0 {
        out.push('\n');
        return hotspot_map;
    }

    // Frame Stats (strictly upid = ?1, uses idx_frame_upid_ts).
    let (total_frames, janky_frames, worst_frame_ns): (i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),
                    SUM(CASE WHEN (jank_type & ~2049) != 0 OR present_type = 'DROPPED' OR (present_type = 'LATE' AND dur > 16666667) THEN 1 ELSE 0 END),
                    COALESCE(MAX(dur), 0)
             FROM frame_timeline
             WHERE upid = ?1 AND is_expected = 0
               AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)",
            params![upid],
            |r| {
                Ok((
                    r.get::<_, i64>(0).unwrap_or(0),
                    r.get::<_, Option<i64>>(1).unwrap_or(None).unwrap_or(0),
                    r.get::<_, i64>(2).unwrap_or(0),
                ))
            },
        )
        .unwrap_or((0, 0, 0));
    let jank_pct = if total_frames > 0 {
        (janky_frames as f64 * 100.0) / total_frames as f64
    } else {
        0.0
    };
    let mut top_janks: Vec<String> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT jank_label, COUNT(*) AS c FROM frame_timeline
         WHERE upid = ?1 AND is_expected = 0
           AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)
           AND jank_label != '' AND jank_label != 'None' AND jank_label != 'NonAnimating'
         GROUP BY jank_label ORDER BY c DESC LIMIT 3",
    ) {
        if let Ok(mut rows) = stmt.query(params![upid]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(lbl), Ok(cnt)) = (r.get::<_, String>(0), r.get::<_, i64>(1)) {
                    top_janks.push(format!("{lbl} ({cnt})"));
                }
            }
        };
    }
    let jank_types_str = if top_janks.is_empty() {
        String::from("None")
    } else {
        top_janks.join(", ")
    };
    out.push_str(&format!(
        "Frames: Total={total_frames} | Janky={janky_frames} ({jank_pct:.1}%) | Worst={:.2} ms | Top Jank Types: {jank_types_str}\n",
        worst_frame_ns as f64 / 1_000_000.0
    ));

    // Memory Stats (indexed track lookup -> idx_counter_track_ts seek).
    let (rss_start, rss_peak, rss_end) = query_counter_stats_for_name(conn, upid, "mem.rss");
    let (anon_start, _, anon_end) = query_counter_stats_for_name(conn, upid, "mem.rss.anon");

    let track_clause = if !app_track_ids.is_empty() {
        let joined = app_track_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        format!("s.track_id IN ({joined}) AND s.upid = ?1")
    } else {
        String::from("s.upid = ?1")
    };

    let (gc_cnt, gc_max_ns): (i64, i64) = if Instant::now() < deadline {
        let gc_sql = format!(
            "SELECT COUNT(*), COALESCE(MAX(s.dur), 0) FROM (
                 SELECT s.dur, s.name FROM slice s
                 WHERE {track_clause} AND COALESCE(s.is_incomplete, 0) = 0
                 ORDER BY s.dur DESC LIMIT 2000
             ) s
             WHERE s.name LIKE '%GC%' OR s.name LIKE '%concurrent copying%'
                OR s.name LIKE '%CollectorTransition%' OR s.name LIKE '%gc_pause%'"
        );
        conn.query_row(&gc_sql, params![upid], |r| {
            Ok((r.get::<_, i64>(0).unwrap_or(0), r.get::<_, i64>(1).unwrap_or(0)))
        })
        .unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    let mb = 1024.0 * 1024.0;
    out.push_str(&format!(
        "Memory: RSS Start={:.1} MB / Peak={:.1} MB / End={:.1} MB | Net Anon Delta={:+.1} MB | GC Pauses={gc_cnt} (Max={:.2} ms)\n",
        rss_start / mb,
        rss_peak / mb,
        rss_end / mb,
        (anon_end - anon_start) / mb,
        gc_max_ns as f64 / 1_000_000.0
    ));

    // CPU & Thread Stats (strictly upid = ?1).
    let active_threads: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM thread WHERE upid = ?1",
            params![upid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let mut main_ts_run_ns = 0i64;
    let mut main_runnable_ns = 0i64;
    let mut main_sleep_ns = 0i64;
    let mut main_io_ns = 0i64;
    let main_utid = resolve_main_utid(conn, upid);
    if let Some(m_utid) = main_utid {
        // Compute Running/Runnable/Sleeping/IO-Wait in ONE indexed scan on idx_state_utid_ts(utid, ts)
        // instead of full-scanning the unindexed `sched(utid)` table.
        if let Ok(mut stmt) = conn.prepare(
            "SELECT state, io_wait, COALESCE(SUM(dur), 0)
             FROM thread_state
             WHERE utid = ?1 AND dur > 0
             GROUP BY state, io_wait
             LIMIT 64",
        ) {
            if let Ok(mut rows) = stmt.query(params![m_utid]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(st), Ok(io_w), Ok(sum_d)) = (
                        r.get::<_, String>(0),
                        r.get::<_, i32>(1),
                        r.get::<_, i64>(2),
                    ) {
                        match st.trim().to_ascii_lowercase().as_str() {
                            "running" | "run" => {
                                main_ts_run_ns = main_ts_run_ns.saturating_add(sum_d);
                            }
                            "r" | "r+" | "runnable" => {
                                main_runnable_ns = main_runnable_ns.saturating_add(sum_d);
                            }
                            "d" | "dk" | "uninterruptible" | "uninterruptible sleep"
                            | "uninterruptible_sleep" => {
                                main_io_ns = main_io_ns.saturating_add(sum_d);
                            }
                            _ if io_w != 0 => {
                                main_io_ns = main_io_ns.saturating_add(sum_d);
                            }
                            "s" | "sleeping" => {
                                main_sleep_ns = main_sleep_ns.saturating_add(sum_d);
                            }
                            _ => {
                                main_sleep_ns = main_sleep_ns.saturating_add(sum_d);
                            }
                        }
                    }
                }
            };
        }
    }
    let main_run_ns = main_ts_run_ns;
    log::info!(
        "Executive profile upid={upid} main_utid={main_utid:?}: running={:.1}ms runnable={:.1}ms sleeping={:.1}ms io_wait={:.1}ms",
        main_run_ns as f64 / 1_000_000.0,
        main_runnable_ns as f64 / 1_000_000.0,
        main_sleep_ns as f64 / 1_000_000.0,
        main_io_ns as f64 / 1_000_000.0
    );
    let (sync_binder_cnt, sync_binder_max_ns): (i64, i64) = if Instant::now() < deadline {
        conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(b.dur), 0)
             FROM binder_txns b
             JOIN thread t ON t.utid = b.client_utid
             WHERE b.client_upid = ?1 AND b.is_reply = 0
               AND (b.flags & 1) = 0 AND t.is_main_thread = 1",
            params![upid],
            |r| Ok((r.get::<_, i64>(0).unwrap_or(0), r.get::<_, i64>(1).unwrap_or(0))),
        )
        .unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    out.push_str(&format!(
        "CPU & Threads: Active Threads={active_threads} | Main Running={:.1} ms / Runnable={:.1} ms / Sleeping={:.1} ms / IO-Wait={:.1} ms\n",
        main_run_ns as f64 / 1_000_000.0,
        main_runnable_ns as f64 / 1_000_000.0,
        main_sleep_ns as f64 / 1_000_000.0,
        main_io_ns as f64 / 1_000_000.0
    ));
    out.push_str(&format!(
        "Sync Main-Thread Binder Calls: {sync_binder_cnt} (Max={:.2} ms)\n",
        sync_binder_max_ns as f64 / 1_000_000.0
    ));

    // TOP 10 SLOWEST / MOST EXPENSIVE SLICES FOR THIS APP (always emitted, never gated by remaining deadline).
    let mut hotspots: Vec<(String, i64, i64, f64, i64, String)> = Vec::new();
    {
        let idle_exclude = "AND s.name NOT IN ('waitForever', 'nativePollOnce', 'epoll_wait', 'Looper.loopOnce')
                            AND s.name NOT LIKE 'waiting for GPU completion%'
                            AND s.name NOT LIKE '%nativePollOnce%'
                            AND s.name NOT LIKE '%epoll_wait%'
                            AND s.name NOT LIKE '%Looper.loopOnce%'";
        let hotspot_sql = if !app_track_ids.is_empty() {
            format!(
                "SELECT s.name, COUNT(*) AS cnt, SUM(s.dur) AS tot, AVG(s.dur) AS avg_d, MAX(s.dur) AS max_d,
                        COALESCE(MAX(CASE WHEN t.is_main_thread = 1 THEN 'main' ELSE NULLIF(t.name, '') END), 'unknown')
                 FROM slice s
                 LEFT JOIN thread t ON t.utid = s.utid
                 WHERE {track_clause} AND COALESCE(s.is_incomplete, 0) = 0 AND s.dur > 0
                   {idle_exclude}
                 GROUP BY s.name
                 ORDER BY tot DESC
                 LIMIT 100"
            )
        } else {
            format!(
                "SELECT s.name, COUNT(*) AS cnt, SUM(s.dur) AS tot, AVG(s.dur) AS avg_d, MAX(s.dur) AS max_d,
                        COALESCE(MAX(CASE WHEN t.is_main_thread = 1 THEN 'main' ELSE NULLIF(t.name, '') END), 'unknown')
                 FROM slice s
                 JOIN track tr ON tr.id = s.track_id
                 LEFT JOIN thread t ON t.utid = s.utid
                 WHERE tr.upid = ?1 AND COALESCE(s.is_incomplete, 0) = 0 AND s.dur > 0
                   {idle_exclude}
                 GROUP BY s.name
                 ORDER BY tot DESC
                 LIMIT 100"
            )
        };
        if let Ok(mut stmt) = conn.prepare(&hotspot_sql) {
            if let Ok(mut rows) = stmt.query(params![upid]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(name), Ok(cnt), Ok(tot), Ok(avg_d), Ok(max_d), Ok(tname)) = (
                        r.get::<_, String>(0),
                        r.get::<_, i64>(1),
                        r.get::<_, i64>(2),
                        r.get::<_, f64>(3),
                        r.get::<_, i64>(4),
                        r.get::<_, String>(5),
                    ) {
                        hotspot_map.insert(name.clone(), (cnt, tot, avg_d, max_d));
                        if hotspots.len() < 10 {
                            hotspots.push((name, cnt, tot, avg_d, max_d, tname));
                        }
                    }
                }
            };
        }
    }
    if !hotspots.is_empty() {
        out.push_str("\nTOP 10 SLOWEST / MOST EXPENSIVE SLICES\n");
        out.push_str("Name | Count | Total ms | Avg ms | Max ms | Thread\n");
        for (name, cnt, tot, avg_d, max_d, tname) in hotspots {
            out.push_str(&format!(
                "  {} | {} | {:.2} ms | {:.2} ms | {:.2} ms | {}\n",
                name.chars().take(64).collect::<String>(),
                cnt,
                tot as f64 / 1_000_000.0,
                avg_d / 1_000_000.0,
                max_d as f64 / 1_000_000.0,
                tname
            ));
        }
    }
    out.push('\n');
    hotspot_map
}

fn write_prioritized_checklist(
    out: &mut String,
    items: &[&crate::models::BugFinding],
) {
    let grouped = crate::analyzer::bug_finder::build_grouped_improvements_from_refs(items);
    if grouped.is_empty() {
        return;
    }
    out.push_str("PRIORITIZED IMPROVEMENT CHECKLIST\n");
    out.push_str("------------------------------------------------------------\n");
    for (item, sub_kind, worst_dur_ns) in &grouped {
        let worst_ms = (*worst_dur_ns).max(0) as f64 / 1_000_000.0;
        out.push_str(&format!(
            "[ ] #{} [{}][{}] {} ({} hits, {:.1} ms total, worst {:.2} ms)\n    Fix: {}\n",
            item.rank,
            item.priority.as_str(),
            sub_kind,
            item.title,
            item.finding_count,
            item.total_impact_ms,
            worst_ms,
            item.action
        ));
    }
    out.push('\n');
}

fn resolve_real_thread_info_cached(
    thread_meta: &HashMap<i32, (String, bool)>,
    tid: i32,
    fallback_name: &str,
) -> (String, bool) {
    if tid > 0 {
        if let Some((tname, is_main)) = thread_meta.get(&tid) {
            if *is_main {
                return (String::from("main"), true);
            }
            if !tname.is_empty() && !tname.starts_with("tid_") {
                return (tname.clone(), false);
            }
            if !fallback_name.is_empty() && !fallback_name.starts_with("tid_") {
                return (fallback_name.to_string(), false);
            }
            if !tname.is_empty() {
                return (tname.clone(), false);
            }
        }
    }
    let clean = if fallback_name.is_empty() {
        format!("tid_{tid}")
    } else {
        fallback_name.to_string()
    };
    let is_main = clean == "main";
    (clean, is_main)
}

fn resolve_main_utid(conn: &Connection, upid: i64) -> Option<i64> {
    if upid <= 0 {
        return None;
    }
    conn.query_row(
        "SELECT utid FROM thread
         WHERE upid = ?1 AND (is_main_thread = 1 OR tid = (SELECT pid FROM process WHERE upid = ?1))
         ORDER BY is_main_thread DESC LIMIT 1",
        params![upid],
        |r| r.get::<_, i64>(0),
    )
    .ok()
}

fn format_mem_counter_val(val: f64, unit: &str, track_name: &str, peak_val: f64) -> String {
    let lower_unit = unit.trim().to_ascii_lowercase();
    let lower_name = track_name.to_ascii_lowercase();
    if lower_unit == "bytes" || peak_val > 10_000_000.0 {
        format!("{:.1} MB", val / 1_048_576.0)
    } else if lower_unit == "kb"
        || lower_unit == "kib"
        || (lower_name.contains("mem.") && peak_val > 1_024.0)
    {
        format!("{:.1} MB", val / 1_024.0)
    } else if !unit.trim().is_empty() {
        format!("{val:.1} {}", unit.trim())
    } else {
        format!("{val:.1}")
    }
}

#[derive(Debug, Clone, Copy)]
struct TablePresence {
    has_logs: bool,
    has_binder: bool,
    has_args: bool,
    has_frames: bool,
    has_thread_state: bool,
    has_counters: bool,
}

impl TablePresence {
    fn probe(conn: &Connection) -> Self {
        let has_row = |sql: &str| -> bool {
            conn.query_row(sql, [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                != 0
        };
        Self {
            has_logs: has_row("SELECT EXISTS(SELECT 1 FROM android_logs LIMIT 1)"),
            has_binder: has_row("SELECT EXISTS(SELECT 1 FROM binder_txns LIMIT 1)"),
            has_args: has_row("SELECT EXISTS(SELECT 1 FROM args LIMIT 1)"),
            has_frames: has_row("SELECT EXISTS(SELECT 1 FROM frame_timeline LIMIT 1)"),
            has_thread_state: has_row("SELECT EXISTS(SELECT 1 FROM thread_state LIMIT 1)"),
            has_counters: has_row("SELECT EXISTS(SELECT 1 FROM counter LIMIT 1)"),
        }
    }
}

/// Normalizes a raw slice name into `out` in-place (zero allocation after warmup),
/// stripping `" - resynced to ..."` suffixes and trailing numeric frame/vsync tokens
/// so e.g. `Choreographer#doFrame 529473552` and `DrawFrames 529473552` aggregate together.
fn normalize_slice_name_into(raw: &str, out: &mut String) {
    let mut s = raw.trim();
    if let Some(pos) = s.find(" - resynced") {
        s = s[..pos].trim_end();
    }
    loop {
        let bytes = s.as_bytes();
        if bytes.is_empty() {
            break;
        }
        // Strip trailing `#<digits>` frame/cookie suffix.
        if let Some(hash_pos) = s.rfind('#') {
            let tail = &s[hash_pos + 1..];
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                let prefix = s[..hash_pos].trim_end();
                if !prefix.is_empty() {
                    s = prefix;
                    continue;
                }
            }
        }
        // Strip trailing `<whitespace><digits>` frame/vsync token (e.g. ` 529473552`).
        if let Some(ws_pos) = s.rfind(|c: char| c.is_ascii_whitespace()) {
            let tail = s[ws_pos..].trim_start();
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                let prefix = s[..ws_pos].trim_end();
                if !prefix.is_empty() {
                    s = prefix;
                    continue;
                }
            }
        }
        break;
    }
    out.clear();
    out.push_str(s);
}

#[inline]
fn normalize_slice_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    normalize_slice_name_into(raw, &mut out);
    out
}

#[derive(Debug, Clone, Default)]
struct RecurrenceStat {
    count: i64,
    total_dur_ns: i64,
    max_dur_ns: i64,
    /// Top 3 worst `(ts_ns, dur_ns)` occurrences sorted descending by `dur_ns`.
    top_hits: [(i64, i64); 3],
    top_len: u8,
}

impl RecurrenceStat {
    #[inline]
    fn record(&mut self, ts_ns: i64, dur_ns: i64) {
        self.count = self.count.saturating_add(1);
        self.total_dur_ns = self.total_dur_ns.saturating_add(dur_ns);
        if dur_ns > self.max_dur_ns {
            self.max_dur_ns = dur_ns;
        }
        let len = self.top_len as usize;
        if len < 3 {
            self.top_hits[len] = (ts_ns, dur_ns);
            self.top_len += 1;
            let mut i = len;
            while i > 0 && self.top_hits[i].1 > self.top_hits[i - 1].1 {
                self.top_hits.swap(i, i - 1);
                i -= 1;
            }
        } else if dur_ns > self.top_hits[2].1 {
            self.top_hits[2] = (ts_ns, dur_ns);
            if self.top_hits[2].1 > self.top_hits[1].1 {
                self.top_hits.swap(2, 1);
                if self.top_hits[1].1 > self.top_hits[0].1 {
                    self.top_hits.swap(1, 0);
                }
            }
        }
    }

    #[inline]
    fn merge_grouped(&mut self, count: i64, total_dur_ns: i64, max_dur_ns: i64) {
        self.count = self.count.saturating_add(count);
        self.total_dur_ns = self.total_dur_ns.saturating_add(total_dur_ns);
        if max_dur_ns > self.max_dur_ns {
            self.max_dur_ns = max_dur_ns;
        }
    }
}

/// Computes a single in-memory `AHashMap<String, RecurrenceStat>` ONCE before the top-25
/// enrichment loop, seeded from the app's TOP-100 grouped slice summary and refined via
/// at most one bounded zero-allocation pass over `track_id IN (app_tracks)`.
#[allow(clippy::too_many_arguments)]
fn build_recurrence_stats_map(
    conn: &Connection,
    scope_upid: i64,
    app_track_ids: &[i64],
    items: &[&crate::models::BugFinding],
    enrich_set: &HashSet<usize>,
    hotspot_map: &HashMap<String, (i64, i64, f64, i64)>,
    deadline: Instant,
) -> AHashMap<String, RecurrenceStat> {
    let mut fallback: AHashMap<String, RecurrenceStat> = AHashMap::new();
    let mut scanned: AHashMap<String, RecurrenceStat> = AHashMap::new();
    let mut norm_buf = String::with_capacity(64);

    // Seed grouped fallback stats from the already-computed TOP 100 hotspot summary.
    for (raw_name, &(cnt, tot, _avg_d, max_d)) in hotspot_map {
        normalize_slice_name_into(raw_name, &mut norm_buf);
        if !norm_buf.is_empty() {
            fallback
                .entry(norm_buf.clone())
                .or_default()
                .merge_grouped(cnt, tot, max_d);
            scanned.entry(norm_buf.clone()).or_default();
        }
    }

    // Collect exact normalized names for all findings scheduled for deep enrichment.
    let mut pk_stmt = conn.prepare("SELECT name FROM slice WHERE id = ?1").ok();
    for &idx in enrich_set {
        let Some(f) = items.get(idx) else { continue };
        if let Some(sid) = f.slice_id {
            if let Some(ref mut s) = pk_stmt {
                if let Ok(raw) = s.query_row(params![sid], |r| r.get::<_, String>(0)) {
                    normalize_slice_name_into(&raw, &mut norm_buf);
                    if !norm_buf.is_empty() {
                        scanned.entry(norm_buf.clone()).or_default();
                    }
                }
            }
        }
        if let Some(start) = f.title.find('\'') {
            let rest = &f.title[start + 1..];
            if let Some(end) = rest.find('\'') {
                let quoted = &rest[..end];
                normalize_slice_name_into(quoted, &mut norm_buf);
                if !norm_buf.is_empty() {
                    scanned.entry(norm_buf.clone()).or_default();
                }
            }
        }
        if f.category == "Frame Jank & Rendering" && f.slice_id.is_none() {
            scanned
                .entry(String::from("Choreographer#doFrame"))
                .or_default();
            scanned.entry(String::from("DrawFrames")).or_default();
            scanned.entry(String::from("DrawFrame")).or_default();
        }
    }
    drop(pk_stmt);

    // Seed worst hits from reported findings so even a deadline-truncated pass keeps real timestamps.
    for f in items {
        if f.dur_ns <= 0 {
            continue;
        }
        if let Some(start) = f.title.find('\'') {
            let rest = &f.title[start + 1..];
            if let Some(end) = rest.find('\'') {
                normalize_slice_name_into(&rest[..end], &mut norm_buf);
                if let Some(st) = fallback.get_mut(norm_buf.as_str()) {
                    st.record(f.ts_ns, f.dur_ns);
                }
            }
        }
    }

    if scanned.is_empty() {
        return fallback;
    }

    // One bounded streaming pass over the app's tracks (strictly avoiding unindexed `WHERE s.name = ?`).
    let rec_deadline = deadline.min(Instant::now() + Duration::from_millis(250));
    let scan_sql = if !app_track_ids.is_empty() && app_track_ids.len() <= 500 {
        let joined = app_track_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        if scope_upid > 0 {
            Some(format!(
                "SELECT s.name, s.ts, s.dur FROM slice s
                 WHERE s.track_id IN ({joined}) AND s.upid = {scope_upid}
                   AND COALESCE(s.is_incomplete, 0) = 0 AND s.dur > 0"
            ))
        } else {
            Some(format!(
                "SELECT s.name, s.ts, s.dur FROM slice s
                 WHERE s.track_id IN ({joined})
                   AND COALESCE(s.is_incomplete, 0) = 0 AND s.dur > 0"
            ))
        }
    } else if scope_upid > 0 {
        Some(format!(
            "SELECT s.name, s.ts, s.dur FROM slice s
             WHERE s.upid = {scope_upid}
               AND COALESCE(s.is_incomplete, 0) = 0 AND s.dur > 0"
        ))
    } else {
        None
    };

    let mut completed = false;
    if let (Some(sql), true) = (scan_sql, Instant::now() < rec_deadline) {
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query([]) {
                completed = true;
                let mut row_idx = 0usize;
                while let Ok(Some(r)) = rows.next() {
                    row_idx = row_idx.wrapping_add(1);
                    if (row_idx & 4095) == 0 && Instant::now() >= rec_deadline {
                        completed = false;
                        break;
                    }
                    let Ok(ValueRef::Text(bytes)) = r.get_ref(0) else {
                        continue;
                    };
                    let Ok(raw_name) = std::str::from_utf8(bytes) else {
                        continue;
                    };
                    normalize_slice_name_into(raw_name, &mut norm_buf);
                    if let Some(stat) = scanned.get_mut(norm_buf.as_str()) {
                        let ts = r.get::<_, i64>(1).unwrap_or(0);
                        let dur = r.get::<_, i64>(2).unwrap_or(0);
                        if dur > 0 {
                            stat.record(ts, dur);
                        }
                    }
                }
            }
        }
    }

    // Prefer exact full-pass stats when complete; otherwise merge without under-counting.
    let mut result = fallback;
    for (k, sc) in scanned {
        if sc.count <= 0 {
            continue;
        }
        if completed {
            result.insert(k, sc);
        } else {
            let entry = result.entry(k).or_default();
            if sc.count >= entry.count {
                *entry = sc;
            } else if entry.top_len == 0 && sc.top_len > 0 {
                entry.top_hits = sc.top_hits;
                entry.top_len = sc.top_len;
            }
        }
    }
    result
}

/// Reusable prepared SQLite statements for enriching all top-25 deep findings in `< 60 ms`
/// without per-finding SQL re-compilation, empty-table scans, or unindexed `slice.name` / `sched` scans.
struct EnrichmentStmts<'c> {
    scope_upid: i64,
    stmt_slice_by_id: Option<rusqlite::Statement<'c>>,
    stmt_frame_slice: Option<rusqlite::Statement<'c>>,
    stmt_utid_for_tid: Option<rusqlite::Statement<'c>>,
    stmt_track_for_utid: Option<rusqlite::Statement<'c>>,
    stmt_enclosing_slice: Option<rusqlite::Statement<'c>>,
    stmt_parent_by_id: Option<rusqlite::Statement<'c>>,
    stmt_children: Option<rusqlite::Statement<'c>>,
    stmt_children_depth: Option<rusqlite::Statement<'c>>,
    stmt_state_sum: Option<rusqlite::Statement<'c>>,
    stmt_args: Option<rusqlite::Statement<'c>>,
    stmt_corr_frames: Option<rusqlite::Statement<'c>>,
    stmt_corr_binder: Option<rusqlite::Statement<'c>>,
    stmt_corr_gc: Option<rusqlite::Statement<'c>>,
    stmt_corr_logs: Option<rusqlite::Statement<'c>>,
    mem_candidates: Vec<(i64, String, String)>,
    stmt_mem_stats: Option<rusqlite::Statement<'c>>,
    stmt_mem_start: Option<rusqlite::Statement<'c>>,
    stmt_mem_end: Option<rusqlite::Statement<'c>>,
    stmt_mem_peak: Option<rusqlite::Statement<'c>>,
}

impl<'c> EnrichmentStmts<'c> {
    fn prepare(
        conn: &'c Connection,
        scope_upid: i64,
        app_track_ids: &[i64],
        presence: TablePresence,
    ) -> Self {
        let slice_sql = if scope_upid > 0 {
            "SELECT name, ts, dur, self_dur, track_id, parent_id, arg_set_id, utid, depth
             FROM slice WHERE id = ?1 AND upid = ?2"
        } else {
            "SELECT name, ts, dur, self_dur, track_id, parent_id, arg_set_id, utid, depth
             FROM slice WHERE id = ?1"
        };
        let parent_sql = if scope_upid > 0 {
            "SELECT name, dur, parent_id FROM slice WHERE id = ?1 AND upid = ?2"
        } else {
            "SELECT name, dur, parent_id FROM slice WHERE id = ?1"
        };
        let child_sql = if scope_upid > 0 {
            "SELECT name, dur FROM slice
             WHERE track_id = ?1 AND upid = ?5 AND parent_id = ?2
               AND ts >= ?3 AND ts <= ?4 AND COALESCE(is_incomplete, 0) = 0
             ORDER BY dur DESC LIMIT 4"
        } else {
            "SELECT name, dur FROM slice
             WHERE track_id = ?1 AND parent_id = ?2
               AND ts >= ?3 AND ts <= ?4 AND COALESCE(is_incomplete, 0) = 0
             ORDER BY dur DESC LIMIT 4"
        };
        let child_fb_sql = if scope_upid > 0 {
            "SELECT name, dur FROM slice
             WHERE track_id = ?1 AND upid = ?5 AND depth = ?6 AND id != ?2
               AND ts >= ?3 AND ts <= ?4 AND dur > 0 AND COALESCE(is_incomplete, 0) = 0
             ORDER BY dur DESC LIMIT 4"
        } else {
            "SELECT name, dur FROM slice
             WHERE track_id = ?1 AND depth = ?5 AND id != ?2
               AND ts >= ?3 AND ts <= ?4 AND dur > 0 AND COALESCE(is_incomplete, 0) = 0
             ORDER BY dur DESC LIMIT 4"
        };
        let state_sql = if scope_upid > 0 {
            "SELECT ts.ts, ts.dur, ts.state, ts.io_wait, COALESCE(ts.blocked_function, '')
             FROM thread_state ts
             JOIN thread t ON t.utid = ts.utid
             WHERE ts.utid = ?1 AND t.upid = ?4 AND ts.dur > 0
               AND ts.ts >= ?5 AND ts.ts < ?3 AND (ts.ts + ts.dur) > ?2
             LIMIT 512"
        } else {
            "SELECT ts.ts, ts.dur, ts.state, ts.io_wait, COALESCE(ts.blocked_function, '')
             FROM thread_state ts
             WHERE ts.utid = ?1 AND ts.dur > 0
               AND ts.ts >= ?4 AND ts.ts < ?3 AND (ts.ts + ts.dur) > ?2
             LIMIT 512"
        };

        let stmt_frame_slice = if scope_upid > 0 && presence.has_frames {
            let mut ui_track_ids: Vec<i64> = Vec::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT tr.id FROM track tr
                 JOIN thread t ON t.utid = tr.utid
                 WHERE tr.upid = ?1 AND tr.track_type = 'thread'
                   AND (t.is_main_thread = 1 OR t.name LIKE '%RenderThread%')
                 LIMIT 8",
            ) {
                if let Ok(mut rows) = stmt.query(params![scope_upid]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let Ok(tid) = r.get::<_, i64>(0) {
                            ui_track_ids.push(tid);
                        }
                    }
                }
            }
            if ui_track_ids.is_empty() {
                None
            } else {
                let joined_ui = ui_track_ids
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let frame_sql = format!(
                    "SELECT s.id, s.name, s.ts, s.dur, s.self_dur, s.track_id, s.parent_id, s.arg_set_id, s.utid, s.depth
                     FROM slice s
                     WHERE s.track_id IN ({joined_ui})
                       AND s.ts >= ?1 AND s.ts < ?3 AND (s.ts + MAX(s.dur, 0)) > ?2
                       AND COALESCE(s.is_incomplete, 0) = 0
                       AND (s.name LIKE '%Choreographer#doFrame%' OR s.name LIKE '%DrawFrame%')
                     ORDER BY CASE WHEN s.name LIKE '%Choreographer#doFrame%' THEN 0 ELSE 1 END, s.dur DESC
                     LIMIT 1"
                );
                conn.prepare(&frame_sql).ok()
            }
        } else {
            None
        };

        let joined_tracks = if app_track_ids.is_empty() {
            String::new()
        } else {
            app_track_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let stmt_corr_gc = if scope_upid > 0 && !joined_tracks.is_empty() {
            let gc_sql = format!(
                "SELECT ts, dur, name FROM slice
                 WHERE track_id IN ({joined_tracks}) AND upid = ?1 AND COALESCE(is_incomplete, 0) = 0
                   AND ts >= ?2 AND ts <= ?3
                   AND (name LIKE '%GC%' OR name LIKE '%concurrent copying%' OR name LIKE '%CollectorTransition%')
                 ORDER BY dur DESC LIMIT 3"
            );
            conn.prepare(&gc_sql).ok()
        } else {
            None
        };

        let mut mem_candidates: Vec<(i64, String, String)> = Vec::new();
        if presence.has_counters {
            let mem_sql = if scope_upid > 0 {
                "SELECT id, name, COALESCE(unit, '') FROM track
                 WHERE track_type = 'counter' AND upid = ?1
                 ORDER BY CASE name
                     WHEN 'mem.rss' THEN 0
                     WHEN 'mem.rss.anon' THEN 1
                     WHEN 'mem.rss.file' THEN 2
                     WHEN 'mem.swap' THEN 3
                     ELSE 4 END
                 LIMIT 24"
            } else {
                "SELECT id, name, COALESCE(unit, '') FROM track
                 WHERE track_type = 'counter'
                 ORDER BY CASE name
                     WHEN 'mem.rss' THEN 0
                     WHEN 'mem.rss.anon' THEN 1
                     WHEN 'mem.rss.file' THEN 2
                     WHEN 'mem.swap' THEN 3
                     ELSE 4 END
                 LIMIT 24"
            };
            if let Ok(mut stmt) = conn.prepare(mem_sql) {
                let qres = if scope_upid > 0 {
                    stmt.query(params![scope_upid])
                } else {
                    stmt.query([])
                };
                if let Ok(mut rows) = qres {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(id), Ok(name), Ok(unit)) = (
                            r.get::<_, i64>(0),
                            r.get::<_, String>(1),
                            r.get::<_, String>(2),
                        ) {
                            mem_candidates.push((id, name, unit));
                        }
                    }
                }
            }
        }
        let has_mem_candidates = !mem_candidates.is_empty();

        Self {
            scope_upid,
            stmt_slice_by_id: conn.prepare(slice_sql).ok(),
            stmt_frame_slice,
            stmt_utid_for_tid: if scope_upid > 0 {
                conn.prepare("SELECT utid FROM thread WHERE upid = ?1 AND tid = ?2 LIMIT 1")
                    .ok()
            } else {
                None
            },
            stmt_track_for_utid: conn
                .prepare("SELECT id FROM track WHERE utid = ?1 AND track_type = 'thread' LIMIT 1")
                .ok(),
            stmt_enclosing_slice: conn
                .prepare(
                    "SELECT name, dur FROM slice
                     WHERE track_id = ?1 AND ts >= ?2 AND ts <= ?3
                       AND (ts + MAX(dur, 0)) > ?3
                       AND COALESCE(is_incomplete, 0) = 0
                       AND name NOT LIKE '%epoll%'
                       AND name NOT LIKE '%nativePollOnce%'
                       AND name NOT LIKE '%waitForever%'
                       AND name NOT LIKE '%Looper%'
                     ORDER BY dur DESC
                     LIMIT 1",
                )
                .ok(),
            stmt_parent_by_id: conn.prepare(parent_sql).ok(),
            stmt_children: conn.prepare(child_sql).ok(),
            stmt_children_depth: conn.prepare(child_fb_sql).ok(),
            stmt_state_sum: if presence.has_thread_state {
                conn.prepare(state_sql).ok()
            } else {
                None
            },
            stmt_args: if presence.has_args {
                conn.prepare(
                    "SELECT key, COALESCE(string_value, CAST(int_value AS TEXT), CAST(real_value AS TEXT), '')
                     FROM args WHERE arg_set_id = ?1 LIMIT 8",
                )
                .ok()
            } else {
                None
            },
            stmt_corr_frames: if scope_upid > 0 && presence.has_frames {
                conn.prepare(
                    "SELECT ts, dur, jank_label FROM frame_timeline
                     WHERE upid = ?1 AND upid > 0 AND is_expected = 0
                       AND NOT ((jank_type & 2048) != 0 AND (jank_type & ~2049) = 0)
                       AND ((jank_type & ~2049) != 0 OR present_type = 'DROPPED' OR (present_type = 'LATE' AND dur > 16666667))
                       AND ts >= ?2 AND ts <= ?3
                     ORDER BY dur DESC LIMIT 4",
                )
                .ok()
            } else {
                None
            },
            stmt_corr_binder: if scope_upid > 0 && presence.has_binder {
                conn.prepare(
                    "SELECT b.ts, b.dur, b.interface_name FROM binder_txns b
                     JOIN thread t ON t.utid = b.client_utid
                     WHERE b.client_upid = ?1 AND b.client_upid > 0 AND b.is_reply = 0
                       AND (b.flags & 1) = 0 AND t.is_main_thread = 1
                       AND b.ts >= ?2 AND b.ts <= ?3
                     ORDER BY b.dur DESC LIMIT 4",
                )
                .ok()
            } else {
                None
            },
            stmt_corr_gc,
            stmt_corr_logs: if scope_upid > 0 && presence.has_logs {
                conn.prepare(
                    "SELECT ts, prio, tag, msg FROM android_logs
                     WHERE upid = ?1 AND prio >= 5 AND ts >= ?2 AND ts <= ?3
                     ORDER BY ts ASC LIMIT 4",
                )
                .ok()
            } else {
                None
            },
            mem_candidates,
            stmt_mem_stats: if has_mem_candidates {
                conn.prepare(
                    "SELECT COUNT(*), MIN(ts), MAX(ts), MIN(value) FROM counter WHERE track_id = ?1",
                )
                .ok()
            } else {
                None
            },
            stmt_mem_start: if has_mem_candidates {
                conn.prepare("SELECT value FROM counter WHERE track_id = ?1 ORDER BY ts ASC LIMIT 1")
                    .ok()
            } else {
                None
            },
            stmt_mem_end: if has_mem_candidates {
                conn.prepare(
                    "SELECT value FROM counter WHERE track_id = ?1 ORDER BY ts DESC LIMIT 1",
                )
                .ok()
            } else {
                None
            },
            stmt_mem_peak: if has_mem_candidates {
                conn.prepare(
                    "SELECT ts, value FROM counter WHERE track_id = ?1 ORDER BY value DESC LIMIT 1",
                )
                .ok()
            } else {
                None
            },
        }
    }
}

fn write_memory_trajectory(
    out: &mut String,
    stmts: &mut EnrichmentStmts<'_>,
    f: &crate::models::BugFinding,
    base_ts: i64,
    finding_deadline: Instant,
) {
    if stmts.mem_candidates.is_empty() || Instant::now() >= finding_deadline {
        return;
    }

    let hay = format!("{} {}", f.title, f.evidence_summary).to_ascii_lowercase();
    let Some((track_id, track_name, unit)) = stmts
        .mem_candidates
        .iter()
        .filter(|(_, nm, _)| !nm.is_empty() && hay.contains(&nm.to_ascii_lowercase()))
        .max_by_key(|(_, nm, _)| nm.len())
        .or_else(|| stmts.mem_candidates.first())
        .cloned()
    else {
        return;
    };

    let Some(ref mut stats_stmt) = stmts.stmt_mem_stats else {
        return;
    };
    let stats_res = stats_stmt.query_row(params![track_id], |r| {
        Ok((
            r.get::<_, i64>(0).unwrap_or(0),
            r.get::<_, Option<i64>>(1)?.unwrap_or(0),
            r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
        ))
    });
    let Ok((cnt, _min_ts, max_ts, min_val)) = stats_res else {
        return;
    };
    if cnt <= 0 || Instant::now() >= finding_deadline {
        return;
    }

    let start_val: f64 = stmts
        .stmt_mem_start
        .as_mut()
        .and_then(|s| s.query_row(params![track_id], |r| r.get(0)).ok())
        .unwrap_or(min_val);
    let end_val: f64 = stmts
        .stmt_mem_end
        .as_mut()
        .and_then(|s| s.query_row(params![track_id], |r| r.get(0)).ok())
        .unwrap_or(start_val);
    let (peak_ts, peak_val): (i64, f64) = if Instant::now() < finding_deadline {
        stmts
            .stmt_mem_peak
            .as_mut()
            .and_then(|s| {
                s.query_row(params![track_id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .ok()
            })
            .unwrap_or((max_ts, start_val.max(min_val).max(end_val)))
    } else {
        (max_ts, start_val.max(min_val).max(end_val))
    };
    let peak_rel_s = peak_ts.saturating_sub(base_ts).max(0) as f64 / 1_000_000_000.0;
    out.push_str(&format!(
        "   Memory Trajectory ({track_name}, {cnt} samples): Start={} -> Min={} -> Peak={} (@ +{peak_rel_s:.1}s) -> End={}\n",
        format_mem_counter_val(start_val, &unit, &track_name, peak_val),
        format_mem_counter_val(min_val, &unit, &track_name, peak_val),
        format_mem_counter_val(peak_val, &unit, &track_name, peak_val),
        format_mem_counter_val(end_val, &unit, &track_name, peak_val),
    ));
}

#[allow(clippy::too_many_arguments)]
fn write_deep_finding(
    out: &mut String,
    stmts: &mut EnrichmentStmts<'_>,
    idx: usize,
    f: &crate::models::BugFinding,
    main_utid: Option<i64>,
    base_ts: i64,
    do_deep_sql: bool,
    deadline: Instant,
    thread_meta: &HashMap<i32, (String, bool)>,
    recurrence_map: &AHashMap<String, RecurrenceStat>,
) {
    let scope_upid = stmts.scope_upid;
    let rel = fmt_rel_time(f.ts_ns, base_ts);
    let dur_ms = f.dur_ns.max(0) as f64 / 1_000_000.0;
    let finding_deadline = deadline.min(Instant::now() + Duration::from_millis(PER_FINDING_BUDGET_MS));
    let within_budget = do_deep_sql && Instant::now() < finding_deadline;

    // Strict finding-type dispatch:
    // - Counter-only memory findings (`category == "Memory Leaks & GC Pressure" && slice_id.is_none()`)
    //   emit `Self-Time: n/a (counter)` + `Memory Trajectory`.
    // - ALL slice-backed findings (`slice_id.is_some()`, including ART GC pauses) emit real
    //   `Self-Time`, `Call Chain`, `Thread State Breakdown`, `Slice Args`, and nearby events.
    // - Thread-state stalls (`slice_id.is_none()` and not counter memory) emit real `Self-Time`,
    //   `Thread State Breakdown`, and enclosing active slice (if any).
    let is_counter_memory_finding =
        f.category == "Memory Leaks & GC Pressure" && f.slice_id.is_none();
    let is_thread_state_overlap_finding = f.slice_id.is_some()
        && (f.root_cause.contains("Sleeping While Blocked")
            || f.root_cause.contains("Background Freeze")
            || f.root_cause.contains("D-state")
            || f.title.contains("CPU starvation")
            || f.title.contains("CPU core saturation"));
    let is_thread_state_finding =
        (f.slice_id.is_none() || is_thread_state_overlap_finding) && !is_counter_memory_finding;
    let is_frame_finding = !is_counter_memory_finding
        && f.category == "Frame Jank & Rendering"
        && f.slice_id.is_none()
        && f.dur_ns < 2_000_000_000;

    let finding_dur_ns = f.dur_ns.max(0);
    let mut effective_slice_id = f.slice_id;
    let mut self_dur_ns = finding_dur_ns;
    let mut slice_name = String::new();
    let mut slice_track_id: Option<i64> = None;
    let mut slice_parent_id: Option<i64> = None;
    let mut slice_arg_set_id: Option<i64> = None;
    let mut slice_utid: Option<i64> = None;
    let mut slice_depth: i32 = 0;
    let mut slice_ts = f.ts_ns;
    let mut slice_dur = finding_dur_ns;
    let mut chain_ts = f.ts_ns;
    let mut chain_dur = finding_dur_ns;
    let mut enclosing_slice_label: Option<String> = None;

    if within_budget && !is_counter_memory_finding {
        if let Some(sid) = f.slice_id {
            if let Some(ref mut stmt) = stmts.stmt_slice_by_id {
                let mapper = |r: &rusqlite::Row<'_>| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, i32>(8).unwrap_or(0),
                    ))
                };
                let row_res = if scope_upid > 0 {
                    stmt.query_row(params![sid, scope_upid], mapper)
                } else {
                    stmt.query_row(params![sid], mapper)
                };
                if let Ok((nm, ts, d, sd, trid, pid_opt, asid, utid, depth)) = row_res {
                    let enc_dur = d.max(0);
                    slice_name = nm.clone();
                    chain_ts = ts;
                    chain_dur = enc_dur;
                    slice_track_id = Some(trid);
                    slice_parent_id = pid_opt;
                    slice_arg_set_id = asid;
                    slice_utid = utid;
                    slice_depth = depth;
                    if is_thread_state_overlap_finding {
                        // Never overwrite a thread-state finding's Self-Time or breakdown span with
                        // its longer enclosing active slice (fixes PTB-0006 Self-Time > Duration).
                        self_dur_ns = finding_dur_ns;
                        slice_ts = f.ts_ns;
                        slice_dur = finding_dur_ns;
                        enclosing_slice_label = Some(format!(
                            "{nm} ({:.2} ms)",
                            enc_dur as f64 / 1_000_000.0
                        ));
                    } else {
                        slice_ts = ts;
                        slice_dur = enc_dur;
                        self_dur_ns = sd.clamp(0, enc_dur).min(finding_dur_ns);
                    }
                }
            }
        } else if is_frame_finding && scope_upid > 0 && f.ts_ns > 0 {
            if let Some(ref mut stmt) = stmts.stmt_frame_slice {
                let pad = 5_000_000i64;
                let w0 = f.ts_ns.saturating_sub(pad);
                let w1 = f.ts_ns.saturating_add(finding_dur_ns).saturating_add(pad);
                let w_lo_seek = w0.saturating_sub(SLICE_ENCLOSING_LOOKBACK_NS);
                let frame_slice_res = stmt.query_row(params![w_lo_seek, w0, w1], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, Option<i64>>(8)?,
                        r.get::<_, i32>(9).unwrap_or(0),
                    ))
                });
                if let Ok((sid, nm, ts, d, sd, trid, pid_opt, asid, utid, depth)) = frame_slice_res
                {
                    let enc_dur = d.max(0);
                    effective_slice_id = Some(sid);
                    slice_name = nm;
                    slice_ts = ts;
                    slice_dur = enc_dur;
                    chain_ts = ts;
                    chain_dur = enc_dur;
                    self_dur_ns = sd.clamp(0, enc_dur).min(finding_dur_ns);
                    slice_track_id = Some(trid);
                    slice_parent_id = pid_opt;
                    slice_arg_set_id = asid;
                    slice_utid = utid;
                    slice_depth = depth;
                }
            }
        } else if is_thread_state_finding && scope_upid > 0 && f.ts_ns > 0 {
            let target_utid_opt = if f.tid > 0 {
                stmts.stmt_utid_for_tid.as_mut().and_then(|s| {
                    s.query_row(params![scope_upid, f.tid], |r| r.get::<_, i64>(0))
                        .ok()
                })
            } else {
                None
            }
            .or(main_utid);
            if let Some(t_utid) = target_utid_opt {
                if let Some(tr_id) = stmts
                    .stmt_track_for_utid
                    .as_mut()
                    .and_then(|s| s.query_row(params![t_utid], |r| r.get::<_, i64>(0)).ok())
                {
                    if let Some(ref mut enc_stmt) = stmts.stmt_enclosing_slice {
                        let s_lo = f.ts_ns.saturating_sub(SLICE_ENCLOSING_LOOKBACK_NS);
                        if let Ok((ename, edur)) =
                            enc_stmt.query_row(params![tr_id, s_lo, f.ts_ns], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                            })
                        {
                            enclosing_slice_label = Some(format!(
                                "{ename} ({:.2} ms)",
                                edur.max(0) as f64 / 1_000_000.0
                            ));
                        }
                    }
                }
            }
        }
    }

    // Hard invariant: Self-Time can never exceed reported finding Duration.
    self_dur_ns = self_dur_ns.clamp(0, finding_dur_ns);

    let (real_tname, is_main) = resolve_real_thread_info_cached(thread_meta, f.tid, &f.thread_name);
    let sid_label = f
        .slice_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| String::from("n/a"));

    out.push_str(&format!(
        "{}. [{}][{}][{}] {}\n",
        idx + 1,
        f.id,
        f.severity.as_str(),
        f.category,
        f.title
    ));
    if is_counter_memory_finding {
        out.push_str(&format!(
            "   Time: {rel} (ts_ns={}) | Duration: {dur_ms:.2} ms | Self-Time: n/a (counter)\n",
            f.ts_ns
        ));
    } else {
        out.push_str(&format!(
            "   Time: {rel} (ts_ns={}) | Duration: {dur_ms:.2} ms | Self-Time: {:.2} ms\n",
            f.ts_ns,
            self_dur_ns as f64 / 1_000_000.0
        ));
    }
    out.push_str(&format!(
        "   Thread: {real_tname} (TID {}, MainThread={}) | Slice ID: {sid_label}\n",
        f.tid,
        if is_main { "yes" } else { "no" }
    ));

    // Counter-only memory findings: emit fast counter trajectory and skip slice/frame scans completely.
    if is_counter_memory_finding {
        if within_budget {
            write_memory_trajectory(out, stmts, f, base_ts, finding_deadline);
        }
        out.push_str(&format!("   Evidence: {}\n", f.evidence_summary));
        out.push_str(&format!("   Root Cause: {}\n", f.root_cause));
        out.push_str(&format!("   Concrete Code Fix: {}\n\n", f.improvement_action));
        return;
    }

    if let Some(enc) = enclosing_slice_label {
        out.push_str(&format!("   Enclosing Active Slice: {enc}\n"));
    }

    // Call Chain (ROWID parent hops -> current -> up to 4 direct children via idx_slice_track_ts).
    if within_budget && Instant::now() < finding_deadline {
        if let (Some(sid), Some(trid)) = (effective_slice_id, slice_track_id) {
            let mut parents: Vec<String> = Vec::new();
            let mut cur_parent = slice_parent_id;
            if let Some(ref mut pstmt) = stmts.stmt_parent_by_id {
                for _ in 0..4 {
                    let Some(pid_val) = cur_parent else { break };
                    let mapper = |r: &rusqlite::Row<'_>| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                        ))
                    };
                    let pres = if scope_upid > 0 {
                        pstmt.query_row(params![pid_val, scope_upid], mapper)
                    } else {
                        pstmt.query_row(params![pid_val], mapper)
                    };
                    if let Ok((pname, pdur, next_p)) = pres {
                        parents.push(format!("{pname} ({:.2}ms)", pdur as f64 / 1_000_000.0));
                        cur_parent = next_p;
                    } else {
                        break;
                    }
                }
            }
            parents.reverse();

            let mut children: Vec<String> = Vec::new();
            let chain_end_ts = chain_ts.saturating_add(chain_dur);
            if let Some(ref mut stmt) = stmts.stmt_children {
                let qres = if scope_upid > 0 {
                    stmt.query(params![trid, sid, chain_ts, chain_end_ts, scope_upid])
                } else {
                    stmt.query(params![trid, sid, chain_ts, chain_end_ts])
                };
                if let Ok(mut rows) = qres {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(cn), Ok(cd)) = (r.get::<_, String>(0), r.get::<_, i64>(1)) {
                            children.push(format!("{cn} ({:.2}ms)", cd as f64 / 1_000_000.0));
                        }
                    }
                }
            }
            // Fallback strictly to direct children (depth == slice_depth + 1) when parent_id links are absent.
            if children.is_empty() && chain_dur > 0 && Instant::now() < finding_deadline {
                if let Some(ref mut stmt) = stmts.stmt_children_depth {
                    let child_depth = slice_depth.saturating_add(1);
                    let qres = if scope_upid > 0 {
                        stmt.query(params![trid, sid, chain_ts, chain_end_ts, scope_upid, child_depth])
                    } else {
                        stmt.query(params![trid, sid, chain_ts, chain_end_ts, child_depth])
                    };
                    if let Ok(mut rows) = qres {
                        while let Ok(Some(r)) = rows.next() {
                            if let (Ok(cn), Ok(cd)) = (r.get::<_, String>(0), r.get::<_, i64>(1)) {
                                children.push(format!("{cn} ({:.2}ms)", cd as f64 / 1_000_000.0));
                            }
                        }
                    }
                }
            }

            if !parents.is_empty() || !children.is_empty() {
                let mut chain = String::new();
                if !parents.is_empty() {
                    chain.push_str(&parents.join(" -> "));
                    chain.push_str(" -> ");
                }
                chain.push_str(&format!("[{slice_name} ({:.2}ms)]", chain_dur as f64 / 1_000_000.0));
                if !children.is_empty() {
                    chain.push_str(" -> { ");
                    chain.push_str(&children.join(", "));
                    chain.push_str(" }");
                }
                out.push_str(&format!("   Call Chain: {chain}\n"));
            }
        }
    }

    // Thread State Breakdown during [slice_ts, slice_ts+slice_dur] strictly matching same app upid
    // via a SINGLE indexed `thread_state` range scan on `idx_state_utid_ts(utid, ts)` (zero `sched` full scans).
    if within_budget && Instant::now() < finding_deadline {
        let target_utid = slice_utid
            .or_else(|| {
                if scope_upid > 0 && f.tid > 0 {
                    stmts.stmt_utid_for_tid.as_mut().and_then(|s| {
                        s.query_row(params![scope_upid, f.tid], |r| r.get::<_, i64>(0))
                            .ok()
                    })
                } else {
                    None
                }
            })
            .or(if f.slice_id.is_none() { main_utid } else { None });
        if let (Some(utid), true) = (target_utid, slice_ts > 0 && slice_dur > 0) {
            let end_ts = slice_ts.saturating_add(slice_dur);
            let lookback_ns = if slice_dur > THREAD_STATE_LOOKBACK_NS {
                slice_dur.min(120_000_000_000)
            } else {
                THREAD_STATE_LOOKBACK_NS
            };
            let lookback = slice_ts.saturating_sub(lookback_ns);
            let mut run_ns = 0i64;
            let mut runnable_ns = 0i64;
            let mut sleep_ns = 0i64;
            let mut d_ns = 0i64;
            let mut blocked_fns: HashMap<String, i64> = HashMap::new();
            if let Some(ref mut stmt) = stmts.stmt_state_sum {
                let qres = if scope_upid > 0 {
                    stmt.query(params![utid, slice_ts, end_ts, scope_upid, lookback])
                } else {
                    stmt.query(params![utid, slice_ts, end_ts, lookback])
                };
                if let Ok(mut rows) = qres {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(ts), Ok(d), Ok(st), Ok(io_w), Ok(bf)) = (
                            r.get::<_, i64>(0),
                            r.get::<_, i64>(1),
                            r.get::<_, String>(2),
                            r.get::<_, i32>(3),
                            r.get::<_, String>(4),
                        ) {
                            let ov = ts
                                .saturating_add(d)
                                .min(end_ts)
                                .saturating_sub(ts.max(slice_ts))
                                .max(0);
                            match st.trim().to_ascii_lowercase().as_str() {
                                "running" | "run" => run_ns = run_ns.saturating_add(ov),
                                "r" | "r+" | "runnable" => runnable_ns = runnable_ns.saturating_add(ov),
                                "d" | "dk" | "uninterruptible" | "uninterruptible sleep"
                                | "uninterruptible_sleep" => {
                                    d_ns = d_ns.saturating_add(ov);
                                }
                                _ if io_w != 0 => d_ns = d_ns.saturating_add(ov),
                                _ => sleep_ns = sleep_ns.saturating_add(ov),
                            }
                            if !bf.is_empty() && ov > 0 {
                                *blocked_fns.entry(bf).or_insert(0) += ov;
                            }
                        }
                    }
                }
            }
            if run_ns + runnable_ns + sleep_ns + d_ns > 0 {
                let mut bf_vec: Vec<(String, i64)> = blocked_fns.into_iter().collect();
                bf_vec.sort_by(|a, b| b.1.cmp(&a.1));
                let bf_str = if bf_vec.is_empty() {
                    String::new()
                } else {
                    let joined = bf_vec
                        .iter()
                        .take(3)
                        .map(|(n, ns)| format!("{n}({:.2}ms)", *ns as f64 / 1_000_000.0))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(" | blocked_function=[{joined}]")
                };
                out.push_str(&format!(
                    "   Thread State Breakdown: Running={:.2} ms | Runnable={:.2} ms | Sleeping={:.2} ms | D-state/IO={:.2} ms{bf_str}\n",
                    run_ns as f64 / 1_000_000.0,
                    runnable_ns as f64 / 1_000_000.0,
                    sleep_ns as f64 / 1_000_000.0,
                    d_ns as f64 / 1_000_000.0
                ));
            }
        }
    }

    // Slice Args (when present and > 0, uses idx_args_set_id).
    if within_budget && Instant::now() < finding_deadline {
        if let Some(asid) = slice_arg_set_id.filter(|&id| id > 0) {
            if let Some(ref mut stmt) = stmts.stmt_args {
                let mut arg_pairs: Vec<String> = Vec::new();
                if let Ok(mut rows) = stmt.query(params![asid]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(k), Ok(v)) = (r.get::<_, String>(0), r.get::<_, String>(1)) {
                            arg_pairs.push(format!("{k}={v}"));
                        }
                    }
                }
                if !arg_pairs.is_empty() {
                    out.push_str(&format!("   Slice Args: {}\n", arg_pairs.join(", ")));
                }
            }
        }
    }

    // Correlated Nearby Events (±50ms, STRICTLY SAME APP ONLY, per-finding deadline-guarded).
    if within_budget && scope_upid > 0 && f.ts_ns > 0 && Instant::now() < finding_deadline {
        let pad: i64 = 50_000_000;
        let w0 = f.ts_ns.saturating_sub(pad);
        let w1 = f.ts_ns.saturating_add(f.dur_ns.max(0)).saturating_add(pad);
        let mut nearby: Vec<String> = Vec::new();

        if let Some(ref mut stmt) = stmts.stmt_corr_frames {
            if let Ok(mut rows) = stmt.query(params![scope_upid, w0, w1]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(ts), Ok(d), Ok(jl)) = (
                        r.get::<_, i64>(0),
                        r.get::<_, i64>(1),
                        r.get::<_, String>(2),
                    ) {
                        nearby.push(format!(
                            "JANK({} {:.1}ms {})",
                            fmt_rel_time(ts, base_ts),
                            d as f64 / 1_000_000.0,
                            jl
                        ));
                    }
                }
            }
        }
        if let Some(ref mut stmt) = stmts.stmt_corr_binder {
            if let Ok(mut rows) = stmt.query(params![scope_upid, w0, w1]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(ts), Ok(d), Ok(iface)) = (
                        r.get::<_, i64>(0),
                        r.get::<_, i64>(1),
                        r.get::<_, String>(2),
                    ) {
                        nearby.push(format!(
                            "BINDER({} {:.1}ms {})",
                            fmt_rel_time(ts, base_ts),
                            d as f64 / 1_000_000.0,
                            iface
                        ));
                    }
                }
            }
        }
        if Instant::now() < finding_deadline {
            if let Some(ref mut stmt) = stmts.stmt_corr_gc {
                if let Ok(mut rows) = stmt.query(params![scope_upid, w0, w1]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(ts), Ok(d), Ok(nm)) = (
                            r.get::<_, i64>(0),
                            r.get::<_, i64>(1),
                            r.get::<_, String>(2),
                        ) {
                            nearby.push(format!(
                                "GC({} {:.1}ms {})",
                                fmt_rel_time(ts, base_ts),
                                d as f64 / 1_000_000.0,
                                nm.chars().take(40).collect::<String>()
                            ));
                        }
                    }
                }
            }
        }
        if Instant::now() < finding_deadline {
            if let Some(ref mut stmt) = stmts.stmt_corr_logs {
                if let Ok(mut rows) = stmt.query(params![scope_upid, w0, w1]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let (Ok(ts), Ok(prio), Ok(tag), Ok(msg)) = (
                            r.get::<_, i64>(0),
                            r.get::<_, i32>(1),
                            r.get::<_, String>(2),
                            r.get::<_, String>(3),
                        ) {
                            let lvl = match prio {
                                7 => "A",
                                6 => "E",
                                _ => "W",
                            };
                            nearby.push(format!(
                                "LOG({} {lvl}/{tag}: {})",
                                fmt_rel_time(ts, base_ts),
                                msg.chars().take(80).collect::<String>()
                            ));
                        }
                    }
                }
            }
        }
        if !nearby.is_empty() {
            out.push_str(&format!(
                "   Correlated Nearby Events (±50ms, same app): {}\n",
                nearby.join(" | ")
            ));
        }
    }

    // O(1) recurrence lookup from pre-pass normalized map (zero per-finding SQL scans).
    if !slice_name.is_empty() {
        let norm_name = normalize_slice_name(&slice_name);
        let stat_opt = recurrence_map
            .get(norm_name.as_str())
            .or_else(|| recurrence_map.get(slice_name.as_str()));
        if let Some(stat) = stat_opt {
            if stat.count > 0 {
                let avg_d = stat.total_dur_ns as f64 / stat.count as f64;
                let mut worst_hits: Vec<String> = Vec::with_capacity(stat.top_len as usize);
                for k in 0..(stat.top_len as usize) {
                    let (ts, d) = stat.top_hits[k];
                    if d > 0 {
                        let delta_s = ts.saturating_sub(base_ts).max(0) as f64 / 1_000_000_000.0;
                        worst_hits.push(format!("+{delta_s:.2}s ({:.1}ms)", d as f64 / 1_000_000.0));
                    }
                }
                let worst_suffix = if worst_hits.is_empty() {
                    String::new()
                } else {
                    format!(" | worst=[{}]", worst_hits.join(", "))
                };
                let group_suffix = if norm_name != slice_name {
                    format!(" (group={norm_name})")
                } else {
                    String::new()
                };
                out.push_str(&format!(
                    "   Recurrence: count={} | total={:.2} ms | avg={:.2} ms | max={:.2} ms{worst_suffix}{group_suffix}\n",
                    stat.count,
                    stat.total_dur_ns as f64 / 1_000_000.0,
                    avg_d / 1_000_000.0,
                    stat.max_dur_ns as f64 / 1_000_000.0,
                ));
            }
        }
    }

    out.push_str(&format!("   Evidence: {}\n", f.evidence_summary));
    out.push_str(&format!("   Root Cause: {}\n", f.root_cause));
    out.push_str(&format!("   Concrete Code Fix: {}\n\n", f.improvement_action));
}

/// AI-Deep plain-text bug report across all detected Android apps (grouped per package),
/// strictly isolating each app's executive profile, hotspots, checklist, and deep findings.
fn render_all_apps_bugs_txt(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> String {
    let proc_meta = load_process_export_meta(conn);
    let trace_name = opts.trace_name.as_deref().unwrap_or("trace.perfetto-trace");
    let base_ts = summary.map(|s| s.start_ts_ns).unwrap_or(0);
    let dur_s = summary.map(|s| s.duration_ms / 1000.0).unwrap_or(0.0);

    let health_by_upid: std::collections::HashMap<i64, u8> = report
        .app_health_scores
        .iter()
        .map(|h| (h.upid, h.health_score))
        .collect();

    let mut groups_app: BTreeMap<(u8, String, i64), Vec<&crate::models::BugFinding>> =
        BTreeMap::new();
    let mut groups_sys: BTreeMap<(u8, String, i64), Vec<&crate::models::BugFinding>> =
        BTreeMap::new();

    for f in &report.findings {
        let upid = f.upid.unwrap_or(0);
        if upid <= 0 {
            if opts.include_system {
                groups_sys
                    .entry((100, String::from("System / Global"), 0))
                    .or_default()
                    .push(f);
            }
            continue;
        }
        let (label, is_app) = match proc_meta.get(&upid) {
            Some(m) => {
                let lbl = if !m.pkg.is_empty() {
                    m.pkg.clone()
                } else if !m.disp.is_empty() {
                    m.disp.clone()
                } else {
                    format!("upid_{upid}")
                };
                (lbl, m.is_app)
            }
            None => (
                if !f.package_name.is_empty() {
                    f.package_name.clone()
                } else {
                    format!("upid_{upid}")
                },
                false,
            ),
        };
        let score = health_by_upid.get(&upid).copied().unwrap_or(100);
        if is_app {
            groups_app
                .entry((score, label, upid))
                .or_default()
                .push(f);
        } else {
            groups_sys
                .entry((score, label, upid))
                .or_default()
                .push(f);
        }
    }

    let use_sys = opts.include_system || groups_app.is_empty();
    let app_count = groups_app.len();
    let mut out = String::with_capacity(32 * 1024);
    out.push_str("============================================================\n");
    out.push_str("PT BUG FINDER — ALL ANDROID APPS DEEP DIAGNOSTIC REPORT\n");
    out.push_str("============================================================\n");
    out.push_str(&format!("Trace: {trace_name}\n"));
    out.push_str(&format!(
        "Duration: {dur_s:.2}s | Total Findings: {} | Android Apps Flagged: {app_count}\n",
        report.total_findings
    ));
    out.push_str(&format!(
        "Overall Health: {}/100 (Critical: {}, High: {}, Medium: {}, Low: {})\n",
        report.health_score,
        report.critical_count,
        report.high_count,
        report.medium_count,
        report.low_count
    ));
    out.push_str("============================================================\n\n");

    let presence = TablePresence::probe(conn);
    let deadline = Instant::now() + Duration::from_millis(ENRICHMENT_BUDGET_MS);
    let mut enriched_total = 0usize;
    let write_group = |buf: &mut String,
                       score: u8,
                       label: &str,
                       upid: i64,
                       items: &[&crate::models::BugFinding],
                       enriched_so_far: &mut usize| {
        let meta = proc_meta.get(&upid);
        let pid = meta.map(|m| m.pid).unwrap_or(0);
        let thread_meta = load_thread_meta_for_upid(conn, upid);
        let app_track_ids = query_app_thread_track_ids(conn, upid);
        buf.push_str("############################################################\n");
        if pid > 0 {
            buf.push_str(&format!("APP: {label} (PID {pid})\n"));
        } else {
            buf.push_str(&format!("APP: {label}\n"));
        }
        buf.push_str("############################################################\n\n");
        let hotspot_map = write_app_executive_profile(
            buf,
            conn,
            meta,
            upid,
            trace_name,
            dur_s,
            score,
            items,
            &app_track_ids,
            deadline,
        );
        write_prioritized_checklist(buf, items);
        buf.push_str("DEEP DETAILED FINDINGS\n");
        buf.push_str("------------------------------------------------------------\n");
        let remaining_enrich = MAX_ENRICHED_FINDINGS.saturating_sub(*enriched_so_far);
        let enrich_set = select_top_enriched_indices(items, remaining_enrich);
        *enriched_so_far = enriched_so_far.saturating_add(enrich_set.len());
        let main_utid = resolve_main_utid(conn, upid);
        let recurrence_map = build_recurrence_stats_map(
            conn,
            upid,
            &app_track_ids,
            items,
            &enrich_set,
            &hotspot_map,
            deadline,
        );
        let mut stmts = EnrichmentStmts::prepare(conn, upid, &app_track_ids, presence);
        for (i, f) in items.iter().enumerate() {
            write_deep_finding(
                buf,
                &mut stmts,
                i,
                f,
                main_utid,
                base_ts,
                enrich_set.contains(&i),
                deadline,
                &thread_meta,
                &recurrence_map,
            );
        }
    };

    if groups_app.is_empty() && (!use_sys || groups_sys.is_empty()) {
        out.push_str("No app-attributed bugs were detected in this trace.\n");
    } else {
        for ((score, label, upid), items) in &groups_app {
            write_group(&mut out, *score, label, *upid, items, &mut enriched_total);
        }
        if use_sys {
            for ((score, label, upid), items) in &groups_sys {
                write_group(&mut out, *score, label, *upid, items, &mut enriched_total);
            }
        }
    }
    out
}

/// 100% strictly single-app isolated AI-Deep plain-text bug report with Executive Profile,
/// Top 10 Hotspots, Prioritized Checklist, Deep Detailed Findings, and same-app logcat errors.
fn render_selected_app_bugs_txt(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> String {
    let deadline = Instant::now() + Duration::from_millis(ENRICHMENT_BUDGET_MS);
    let proc_meta = load_process_export_meta(conn);
    let trace_name = opts.trace_name.as_deref().unwrap_or("trace.perfetto-trace");
    let base_ts = summary.map(|s| s.start_ts_ns).unwrap_or(0);
    let dur_s = summary.map(|s| s.duration_ms / 1000.0).unwrap_or(0.0);

    let explicit_target = opts.target_upid.or(report.target_upid).filter(|&u| u > 0);
    let (target_upid, auto_selected) = match explicit_target {
        Some(u) => (u, false),
        None => match resolve_auto_target_upid(conn, &proc_meta, report) {
            Some(u) => (u, true),
            None => {
                // No Android app exists in this trace — delegate cleanly instead of returning empty text.
                return render_all_apps_bugs_txt(conn, summary, report, opts);
            }
        },
    };
    let target_meta = proc_meta.get(&target_upid);
    let app_label = match target_meta {
        Some(m) => {
            if !m.pkg.is_empty() {
                m.pkg.clone()
            } else {
                m.disp.clone()
            }
        }
        None => format!("upid_{target_upid}"),
    };

    // Double-assert strict isolation: NEVER include upid=0, None, or another app.
    let filtered: Vec<&crate::models::BugFinding> = report
        .findings
        .iter()
        .filter(|f| f.upid == Some(target_upid))
        .collect();

    let (crit, high, med, low) = severity_breakdown(&filtered);
    let app_score = if filtered.is_empty() {
        100
    } else {
        report
            .app_health_scores
            .iter()
            .find(|h| h.upid == target_upid)
            .map(|h| h.health_score)
            .unwrap_or_else(|| {
                crate::analyzer::bug_finder::compute_health_score(crit, high, med, low)
            })
    };

    let mut out = String::with_capacity(24 * 1024);
    out.push_str("============================================================\n");
    out.push_str("PT BUG FINDER — SELECTED APP DEEP DIAGNOSTIC REPORT\n");
    out.push_str("============================================================\n");
    if auto_selected {
        out.push_str(&format!(
            "Target App: {app_label} (upid={target_upid}, auto-selected top active Android app)\n"
        ));
    } else {
        out.push_str(&format!(
            "Target App: {app_label} (upid={target_upid}, strictly isolated)\n"
        ));
    }
    if filtered.is_empty() {
        out.push_str(&format!(
            "0 bugs detected for {app_label} (Health: 100/100)\n"
        ));
    }
    out.push_str("============================================================\n\n");

    let thread_meta = load_thread_meta_for_upid(conn, target_upid);
    let app_track_ids = query_app_thread_track_ids(conn, target_upid);
    let hotspot_map = write_app_executive_profile(
        &mut out,
        conn,
        target_meta,
        target_upid,
        trace_name,
        dur_s,
        app_score,
        &filtered,
        &app_track_ids,
        deadline,
    );

    let presence = TablePresence::probe(conn);
    if filtered.is_empty() {
        write_same_app_error_logs(&mut out, conn, target_upid, base_ts, presence.has_logs);
        return out;
    }

    write_prioritized_checklist(&mut out, &filtered);

    out.push_str("DEEP DETAILED FINDINGS\n");
    out.push_str("------------------------------------------------------------\n");
    let enrich_set = select_top_enriched_indices(&filtered, MAX_ENRICHED_FINDINGS);
    let main_utid = resolve_main_utid(conn, target_upid);
    let enrich_deadline = Instant::now() + Duration::from_millis(ENRICHMENT_BUDGET_MS);
    let recurrence_map = build_recurrence_stats_map(
        conn,
        target_upid,
        &app_track_ids,
        &filtered,
        &enrich_set,
        &hotspot_map,
        enrich_deadline,
    );
    let mut stmts = EnrichmentStmts::prepare(conn, target_upid, &app_track_ids, presence);
    for (i, f) in filtered.iter().enumerate() {
        write_deep_finding(
            &mut out,
            &mut stmts,
            i,
            f,
            main_utid,
            base_ts,
            enrich_set.contains(&i),
            enrich_deadline,
            &thread_meta,
            &recurrence_map,
        );
    }

    write_same_app_error_logs(&mut out, conn, target_upid, base_ts, presence.has_logs);
    out
}

fn write_same_app_error_logs(
    out: &mut String,
    conn: &Connection,
    upid: i64,
    base_ts: i64,
    has_logs: bool,
) {
    if upid <= 0 || !has_logs {
        return;
    }
    let mut err_logs = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT ts, prio, tag, msg FROM android_logs
         WHERE upid = ?1 AND upid > 0 AND prio >= 5
         ORDER BY ts ASC LIMIT 40",
    ) {
        if let Ok(mut rows) = stmt.query(params![upid]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(ts), Ok(prio), Ok(tag), Ok(msg)) = (
                    r.get::<_, i64>(0),
                    r.get::<_, i32>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                ) {
                    err_logs.push((ts, prio, tag, msg));
                }
            }
        };
    }
    if !err_logs.is_empty() {
        out.push_str("CORRELATED LOGCAT WARNINGS & ERRORS (prio >= 5, SAME APP ONLY)\n");
        out.push_str("------------------------------------------------------------\n");
        for (ts, prio, tag, msg) in err_logs {
            let level = match prio {
                7 => "A",
                6 => "E",
                5 => "W",
                _ => "I",
            };
            out.push_str(&format!(
                "{} {level}/{tag}: {}\n",
                fmt_rel_time(ts, base_ts),
                msg.chars().take(240).collect::<String>()
            ));
        }
    }
}

fn csv_cell(raw: &str) -> String {
    if raw.contains(',') || raw.contains('"') || raw.contains('\n') || raw.contains('\r') {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_string()
    }
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{open_export_readonly_at, TraceDatabase};
    use crate::models::{BugFinding, RuntimeMemoryBudget, Severity};

    fn build_two_app_test_db(tmp_dir: &Path) -> (std::path::PathBuf, TraceSummary, AnalysisReport) {
        let budget = RuntimeMemoryBudget::detect();
        let db = TraceDatabase::create_or_reset(tmp_dir, budget)
            .expect("create synthetic test db");
        let db_path = db.db_path.clone();

        db.conn
            .execute_batch(
                "INSERT INTO process(upid, pid, ppid, uid, name, cmdline, package_name, is_android_app, is_debuggable) VALUES
                    (1, 1001, 1, 10101, 'com.alpha.app', 'com.alpha.app', 'com.alpha.app', 1, 1),
                    (2, 2002, 1, 10202, 'com.beta.app',  'com.beta.app',  'com.beta.app',  1, 0);
                 INSERT INTO thread(utid, tid, upid, name, is_main_thread) VALUES
                    (1, 1001, 1, 'main', 1),
                    (2, 2002, 2, 'main', 1);
                 INSERT INTO track(id, name, track_type, upid, utid, parent_id, unit) VALUES
                    (10, 'main', 'thread', 1, 1, NULL, ''),
                    (11, 'mem.rss', 'counter', 1, NULL, NULL, 'bytes'),
                    (20, 'main', 'thread', 2, 2, NULL, ''),
                    (21, 'mem.rss', 'counter', 2, NULL, NULL, 'bytes');
                 INSERT INTO slice(id, track_id, ts, dur, depth, name, category, arg_set_id, parent_id, utid, upid, self_dur, is_incomplete) VALUES
                    (100, 10, 1000000000, 120000000, 0, 'Choreographer#doFrame', 'gfx', NULL, NULL, 1, 1, 20000000, 0),
                    (101, 10, 1010000000, 100000000, 1, 'AlphaHeavyInflate', 'view', 1, 100, 1, 1, 100000000, 0),
                    (200, 20, 1000000000, 150000000, 0, 'BetaSecretWork', 'gfx', NULL, NULL, 2, 2, 150000000, 0);
                 INSERT INTO args(arg_set_id, key, value_type, int_value, real_value, string_value) VALUES
                    (1, 'layout', 'string', NULL, NULL, 'alpha_main.xml');
                 INSERT INTO thread_state(ts, dur, utid, cpu, state, io_wait, blocked_function, waker_utid) VALUES
                    (1010000000, 80000000, 1, 0, 'Running', 0, '', NULL),
                    (1090000000, 20000000, 1, 0, 'R', 0, '', NULL);
                 INSERT INTO counter(ts, track_id, value, arg_set_id) VALUES
                    (1000000000, 11, 125829120.0, NULL),
                    (1200000000, 11, 157286400.0, NULL),
                    (1000000000, 21, 999999999.0, NULL);
                 INSERT INTO frame_timeline(ts, dur, upid, pid, layer_name, display_frame_token, surface_frame_token, is_expected, is_display_frame, present_type, jank_type, jank_label, on_time_finish, gpu_composition, is_jank) VALUES
                    (1000000000, 42000000, 1, 1001, 'com.alpha.app/MainActivity', 1, 1, 0, 0, 'LATE', 64, 'AppDeadlineMissed', 0, 0, 1),
                    (1000000000, 55000000, 2, 2002, 'com.beta.app/SecretActivity', 2, 2, 0, 0, 'LATE', 64, 'BetaJankLeak', 0, 0, 1);
                 INSERT INTO android_logs(ts, upid, utid, pid, tid, prio, tag, msg) VALUES
                    (1020000000, 1, 1, 1001, 1001, 6, 'AlphaTag', 'Alpha frame deadline missed'),
                    (1020000000, 2, 2, 2002, 2002, 6, 'BetaTag', 'BetaSecretCrashMessage');
                 CREATE INDEX IF NOT EXISTS idx_slice_track_ts ON slice(track_id, ts);
                 CREATE INDEX IF NOT EXISTS idx_state_utid_ts ON thread_state(utid, ts);
                 CREATE INDEX IF NOT EXISTS idx_counter_track_ts ON counter(track_id, ts);
                 CREATE INDEX IF NOT EXISTS idx_frame_upid_ts ON frame_timeline(upid, ts);
                 CREATE INDEX IF NOT EXISTS idx_args_set_id ON args(arg_set_id, key);
                 PRAGMA locking_mode = NORMAL;
                 PRAGMA journal_mode = WAL;",
            )
            .expect("populate synthetic db");
        drop(db);

        let summary = TraceSummary {
            format: String::from("perfetto_pb"),
            file_size_bytes: 1024,
            start_ts_ns: 1_000_000_000,
            end_ts_ns: 2_000_000_000,
            duration_ms: 1000.0,
            process_count: 2,
            thread_count: 2,
            track_count: 4,
            slice_count: 3,
            sched_count: 0,
            counter_count: 3,
            log_count: 2,
            frame_count: 2,
            binder_count: 0,
            heap_object_count: 0,
            callstack_sample_count: 0,
            packets_lost: 0,
        };

        let report = AnalysisReport {
            health_score: 64,
            target_upid: None,
            total_findings: 2,
            critical_count: 0,
            high_count: 2,
            medium_count: 0,
            low_count: 0,
            findings: vec![
                BugFinding {
                    id: String::from("ALPHA-1"),
                    severity: Severity::High,
                    category: String::from("Main Thread Stall"),
                    title: String::from("AlphaHeavyInflate blocked main thread"),
                    ts_ns: 1_010_000_000,
                    dur_ns: 100_000_000,
                    thread_name: String::from("main"),
                    tid: 1001,
                    slice_id: Some(101),
                    upid: Some(1),
                    package_name: String::from("com.alpha.app"),
                    evidence_summary: String::from("Inflated alpha_main.xml on UI thread"),
                    root_cause: String::from("Deep synchronous XML inflation"),
                    improvement_action: String::from("Flatten hierarchy or use Compose"),
                    formatted_time: String::from("+0.01s"),
                    formatted_dur: String::from("100.0 ms"),
                    short_subtitle: String::from("main (TID 1001) • +0.01s • 100.0 ms"),
                },
                BugFinding {
                    id: String::from("BETA-1"),
                    severity: Severity::High,
                    category: String::from("Main Thread Stall"),
                    title: String::from("BetaSecretWork stalled beta UI"),
                    ts_ns: 1_000_000_000,
                    dur_ns: 150_000_000,
                    thread_name: String::from("main"),
                    tid: 2002,
                    slice_id: Some(200),
                    upid: Some(2),
                    package_name: String::from("com.beta.app"),
                    evidence_summary: String::from("BetaSecretEvidence"),
                    root_cause: String::from("BetaSecretCause"),
                    improvement_action: String::from("BetaSecretFix"),
                    formatted_time: String::from("+0.00s"),
                    formatted_dur: String::from("150.0 ms"),
                    short_subtitle: String::from("main (TID 2002) • +0.00s • 150.0 ms"),
                },
            ],
            top_improvements: Vec::new(),
            app_health_scores: Vec::new(),
        };

        (db_path, summary, report)
    }

    #[test]
    fn selected_app_export_strictly_isolates_app_a_under_200ms() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "ptbf_export_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let (db_path, summary, report) = build_two_app_test_db(&tmp_dir);
        let ro_conn = open_export_readonly_at(&db_path, summary.start_ts_ns, summary.end_ts_ns)
            .expect("open readonly export conn");

        let out_file = tmp_dir.join("alpha_export.txt");
        let opts: ExportOptions = serde_json::from_str(
            r#"{"format":"selected_app_bugs_txt","targetUpid":1,"traceName":"synthetic.pftrace"}"#,
        )
        .expect("parse camelCase export opts");

        let started = Instant::now();
        let res = export_to_path(
            &ro_conn,
            Some(&summary),
            &report,
            &opts,
            out_file.to_str().unwrap_or(""),
        )
        .expect("export_to_path succeeds");
        let elapsed = started.elapsed();

        assert!(res.ok, "export result ok must be true");
        assert!(res.bytes_written > 400, "expected > 400 bytes, got {}", res.bytes_written);
        assert!(
            elapsed < Duration::from_millis(200),
            "expected < 200ms export, took {elapsed:?}"
        );

        let content = std::fs::read_to_string(&out_file).expect("read exported file");
        assert!(content.contains("com.alpha.app"));
        assert!(content.contains("APP EXECUTIVE PROFILE"));
        assert!(content.contains("Call Chain:"));
        assert!(content.contains("AlphaHeavyInflate"));

        // Strict single-app isolation: ZERO strings belonging to App B.
        assert!(!content.contains("com.beta.app"));
        assert!(!content.contains("BetaSecretWork"));
        assert!(!content.contains("BetaSecretCrashMessage"));
        assert!(!content.contains("BetaJankLeak"));
        assert!(!content.contains("BETA-1"));

        // Auto-resolution test when targetUpid is omitted/null.
        let auto_opts: ExportOptions =
            serde_json::from_str(r#"{"format":"selected_app_bugs_txt"}"#)
                .expect("parse export opts without targetUpid");
        let auto_payload = generate_copy_payload(&ro_conn, Some(&summary), &report, &auto_opts)
            .expect("auto-resolved copy payload succeeds");
        assert!(auto_payload.len() > 400);
        assert!(auto_payload.contains("auto-selected top active Android app"));

        drop(ro_conn);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
