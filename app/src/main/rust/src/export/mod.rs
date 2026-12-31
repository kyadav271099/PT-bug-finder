//! Copy & Export engine supporting clipboard payloads and streaming POSIX FD writes
//! for AI Fix Prompts, Markdown Engineering Reports, standalone interactive HTML reports,
//! structured JSON bundles, RFC-4180 CSV exports, and trimmed ±2s Bug Context Packs.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::unix::io::FromRawFd;

use std::path::Path;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::db::query_max_slice_dur;
use crate::models::{AnalysisReport, EngineError, EngineResult, PivotRequest, TraceSummary};
use crate::query::{compute_pivot, run_sql};

pub const CLIPBOARD_MAX_BYTES: usize = 380_000;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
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

    let format_name = opts.format.wire_name();
    let target_upid = opts.target_upid.unwrap_or(0);
    let bytes_written = bytes.len() as u64;
    log::info!(
        "Exported format={format_name} target_upid={target_upid} bytes={bytes_written} findings={finding_count} -> {dest_label}"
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
    let finding_count = count_scoped_findings(report, opts);
    let file = File::create(trimmed)?;
    write_and_sync_file(file, &payload, opts, finding_count, trimmed)
}

/// Streams full, untruncated formatted export output directly to a detached Android SAF file descriptor (`out_fd`).
pub fn export_to_fd(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
    out_fd: i32,
) -> EngineResult<ExportResult> {
    if out_fd < 0 {
        return Err(EngineError::InvalidFd(out_fd));
    }
    let payload = render_untruncated_payload(conn, summary, report, opts)?;
    let finding_count = count_scoped_findings(report, opts);
    // SAFETY: Caller detached `out_fd` ownership from Android ParcelFileDescriptor.
    let file = unsafe { File::from_raw_fd(out_fd) };
    write_and_sync_file(file, &payload, opts, finding_count, &format!("fd:{out_fd}"))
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
                   AND (is_jank = 1 OR jank_type > 1 OR present_type IN ('LATE', 'DROPPED') OR on_time_finish = 0 OR dur > 16666667)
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

fn write_app_executive_profile(
    out: &mut String,
    conn: &Connection,
    meta: Option<&ProcessExportMeta>,
    upid: i64,
    trace_name: &str,
    dur_s: f64,
    score: u8,
    items: &[&crate::models::BugFinding],
) {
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
        return;
    }

    // Frame Stats (strictly upid = ?1).
    let (total_frames, janky_frames, worst_frame_ns): (i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),
                    SUM(CASE WHEN is_jank = 1 OR jank_type > 1 OR present_type IN ('LATE', 'DROPPED') OR on_time_finish = 0 OR dur > 16666667 THEN 1 ELSE 0 END),
                    COALESCE(MAX(dur), 0)
             FROM frame_timeline
             WHERE upid = ?1 AND upid > 0 AND is_expected = 0",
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
         WHERE upid = ?1 AND upid > 0 AND is_expected = 0 AND jank_label != '' AND jank_label != 'None'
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

    // Memory Stats (strictly upid = ?1).
    let (rss_start, rss_peak, rss_end): (f64, f64, f64) = {
        let first_val: f64 = conn
            .query_row(
                "SELECT c.value FROM counter c JOIN track tr ON tr.id = c.track_id
                 WHERE tr.upid = ?1 AND tr.upid > 0 AND tr.name = 'mem.rss'
                 ORDER BY c.ts ASC LIMIT 1",
                params![upid],
                |r| r.get(0),
            )
            .unwrap_or(0.0);
        let peak_val: f64 = conn
            .query_row(
                "SELECT COALESCE(MAX(c.value), 0) FROM counter c JOIN track tr ON tr.id = c.track_id
                 WHERE tr.upid = ?1 AND tr.upid > 0 AND tr.name = 'mem.rss'",
                params![upid],
                |r| r.get(0),
            )
            .unwrap_or(0.0);
        let last_val: f64 = conn
            .query_row(
                "SELECT c.value FROM counter c JOIN track tr ON tr.id = c.track_id
                 WHERE tr.upid = ?1 AND tr.upid > 0 AND tr.name = 'mem.rss'
                 ORDER BY c.ts DESC LIMIT 1",
                params![upid],
                |r| r.get(0),
            )
            .unwrap_or(0.0);
        (first_val, peak_val, last_val)
    };
    let anon_start: f64 = conn
        .query_row(
            "SELECT c.value FROM counter c JOIN track tr ON tr.id = c.track_id
             WHERE tr.upid = ?1 AND tr.upid > 0 AND tr.name = 'mem.rss.anon'
             ORDER BY c.ts ASC LIMIT 1",
            params![upid],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    let anon_end: f64 = conn
        .query_row(
            "SELECT c.value FROM counter c JOIN track tr ON tr.id = c.track_id
             WHERE tr.upid = ?1 AND tr.upid > 0 AND tr.name = 'mem.rss.anon'
             ORDER BY c.ts DESC LIMIT 1",
            params![upid],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    let (gc_cnt, gc_max_ns): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(dur), 0) FROM slice
             WHERE upid = ?1 AND upid > 0 AND COALESCE(is_incomplete, 0) = 0
               AND (name LIKE '%GC%' OR name LIKE '%concurrent copying%' OR name LIKE '%CollectorTransition%' OR name LIKE '%gc_pause%')",
            params![upid],
            |r| Ok((r.get::<_, i64>(0).unwrap_or(0), r.get::<_, i64>(1).unwrap_or(0))),
        )
        .unwrap_or((0, 0));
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
            "SELECT COUNT(*) FROM thread WHERE upid = ?1 AND upid > 0",
            params![upid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let mut main_run_ns = 0i64;
    let mut main_runnable_ns = 0i64;
    let mut main_sleep_ns = 0i64;
    let mut main_io_ns = 0i64;
    if let Ok(mut stmt) = conn.prepare(
        "SELECT ts.state, ts.io_wait, SUM(ts.dur)
         FROM thread_state ts
         JOIN thread t ON t.utid = ts.utid
         WHERE t.upid = ?1 AND t.upid > 0 AND t.is_main_thread = 1 AND ts.dur > 0
         GROUP BY ts.state, ts.io_wait",
    ) {
        if let Ok(mut rows) = stmt.query(params![upid]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(st), Ok(io_w), Ok(sum_d)) = (
                    r.get::<_, String>(0),
                    r.get::<_, i32>(1),
                    r.get::<_, i64>(2),
                ) {
                    if st == "Running" {
                        main_run_ns = main_run_ns.saturating_add(sum_d);
                    } else if st == "R" || st == "R+" {
                        main_runnable_ns = main_runnable_ns.saturating_add(sum_d);
                    } else if st == "D" || io_w != 0 {
                        main_io_ns = main_io_ns.saturating_add(sum_d);
                    } else {
                        main_sleep_ns = main_sleep_ns.saturating_add(sum_d);
                    }
                }
            }
        };
    }
    let (sync_binder_cnt, sync_binder_max_ns): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(b.dur), 0)
             FROM binder_txns b
             JOIN thread t ON t.utid = b.client_utid
             WHERE b.client_upid = ?1 AND b.client_upid > 0 AND b.is_reply = 0
               AND (b.flags & 1) = 0 AND t.is_main_thread = 1",
            params![upid],
            |r| Ok((r.get::<_, i64>(0).unwrap_or(0), r.get::<_, i64>(1).unwrap_or(0))),
        )
        .unwrap_or((0, 0));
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

    // TOP 10 SLOWEST / MOST EXPENSIVE SLICES FOR THIS APP (strictly upid = ?1).
    let mut hotspots: Vec<(String, i64, i64, f64, i64, String)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT s.name, COUNT(*) AS cnt, SUM(s.dur) AS tot, AVG(s.dur) AS avg_d, MAX(s.dur) AS max_d,
                COALESCE(MAX(NULLIF(t.name, '')), 'unknown')
         FROM slice s
         LEFT JOIN thread t ON t.utid = s.utid
         WHERE s.upid = ?1 AND s.upid > 0 AND COALESCE(s.is_incomplete, 0) = 0 AND s.dur > 0
         GROUP BY s.name
         ORDER BY tot DESC
         LIMIT 10",
    ) {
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
                    hotspots.push((name, cnt, tot, avg_d, max_d, tname));
                }
            }
        };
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
}

fn write_prioritized_checklist(
    out: &mut String,
    items: &[&crate::models::BugFinding],
) {
    let improvements = crate::analyzer::bug_finder::build_top_improvements_from_refs(items);
    if improvements.is_empty() {
        return;
    }
    let mut worst_by_cat: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for f in items {
        let e = worst_by_cat.entry(f.category.clone()).or_insert(0);
        if f.dur_ns > *e {
            *e = f.dur_ns;
        }
    }
    out.push_str("PRIORITIZED IMPROVEMENT CHECKLIST\n");
    out.push_str("------------------------------------------------------------\n");
    for item in &improvements {
        let worst_ms = worst_by_cat
            .get(&item.category)
            .copied()
            .unwrap_or(0) as f64
            / 1_000_000.0;
        out.push_str(&format!(
            "[ ] #{} [{}] {} ({} hits, {:.1} ms total, worst {:.2} ms)\n    Fix: {}\n",
            item.rank,
            item.priority.as_str(),
            item.title,
            item.finding_count,
            item.total_impact_ms,
            worst_ms,
            item.action
        ));
    }
    out.push('\n');
}

fn resolve_real_thread_info(
    conn: &Connection,
    upid: i64,
    tid: i32,
    fallback_name: &str,
) -> (String, bool) {
    if upid > 0 && tid > 0 {
        if let Ok((tname, is_main)) = conn.query_row(
            "SELECT COALESCE(name, ''), is_main_thread FROM thread WHERE upid = ?1 AND tid = ?2 LIMIT 1",
            params![upid, tid],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)? != 0)),
        ) {
            if !tname.is_empty() && !tname.starts_with("tid_") {
                return (tname, is_main);
            }
            if is_main {
                return (String::from("main"), true);
            }
            if !fallback_name.is_empty() && !fallback_name.starts_with("tid_") {
                return (fallback_name.to_string(), false);
            }
            if !tname.is_empty() {
                return (tname, false);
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

fn write_deep_finding(
    out: &mut String,
    conn: &Connection,
    idx: usize,
    f: &crate::models::BugFinding,
    scope_upid: i64,
    base_ts: i64,
) {
    let rel = fmt_rel_time(f.ts_ns, base_ts);
    let dur_ms = f.dur_ns.max(0) as f64 / 1_000_000.0;

    let mut self_dur_ns = f.dur_ns.max(0);
    let mut slice_name = String::new();
    let mut slice_track_id: Option<i64> = None;
    let mut slice_parent_id: Option<i64> = None;
    let mut slice_arg_set_id: Option<i64> = None;
    let mut slice_utid: Option<i64> = None;
    let mut slice_ts = f.ts_ns;
    let mut slice_dur = f.dur_ns.max(0);

    if let Some(sid) = f.slice_id {
        let row_res = if scope_upid > 0 {
            conn.query_row(
                "SELECT name, ts, dur, self_dur, track_id, parent_id, arg_set_id, utid
                 FROM slice WHERE id = ?1 AND upid = ?2",
                params![sid, scope_upid],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                    ))
                },
            )
        } else {
            conn.query_row(
                "SELECT name, ts, dur, self_dur, track_id, parent_id, arg_set_id, utid
                 FROM slice WHERE id = ?1",
                params![sid],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                    ))
                },
            )
        };
        if let Ok((nm, ts, d, sd, trid, pid_opt, asid, utid)) = row_res {
            slice_name = nm;
            slice_ts = ts;
            slice_dur = d.max(0);
            self_dur_ns = sd.max(0);
            slice_track_id = Some(trid);
            slice_parent_id = pid_opt;
            slice_arg_set_id = asid;
            slice_utid = utid;
        }
    }

    let (real_tname, is_main) = resolve_real_thread_info(conn, scope_upid, f.tid, &f.thread_name);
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
    out.push_str(&format!(
        "   Time: {rel} (ts_ns={}) | Duration: {dur_ms:.2} ms | Self-Time: {:.2} ms\n",
        f.ts_ns,
        self_dur_ns as f64 / 1_000_000.0
    ));
    out.push_str(&format!(
        "   Thread: {real_tname} (TID {}, MainThread={}) | Slice ID: {sid_label}\n",
        f.tid,
        if is_main { "yes" } else { "no" }
    ));

    // Call Chain (parents -> current -> top direct children inside [ts, ts+dur] on same track).
    if let (Some(sid), Some(trid)) = (f.slice_id, slice_track_id) {
        let mut parents: Vec<String> = Vec::new();
        let mut cur_parent = slice_parent_id;
        for _ in 0..6 {
            let Some(pid_val) = cur_parent else { break };
            let pres = if scope_upid > 0 {
                conn.query_row(
                    "SELECT name, dur, parent_id FROM slice WHERE id = ?1 AND upid = ?2",
                    params![pid_val, scope_upid],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                        ))
                    },
                )
            } else {
                conn.query_row(
                    "SELECT name, dur, parent_id FROM slice WHERE id = ?1",
                    params![pid_val],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<i64>>(2)?,
                        ))
                    },
                )
            };
            if let Ok((pname, pdur, next_p)) = pres {
                parents.push(format!("{pname} ({:.2}ms)", pdur as f64 / 1_000_000.0));
                cur_parent = next_p;
            } else {
                break;
            }
        }
        parents.reverse();

        let mut children: Vec<String> = Vec::new();
        let end_ts = slice_ts.saturating_add(slice_dur);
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
        if let Ok(mut stmt) = conn.prepare(child_sql) {
            let qres = if scope_upid > 0 {
                stmt.query(params![trid, sid, slice_ts, end_ts, scope_upid])
            } else {
                stmt.query(params![trid, sid, slice_ts, end_ts])
            };
            if let Ok(mut rows) = qres {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(cn), Ok(cd)) = (r.get::<_, String>(0), r.get::<_, i64>(1)) {
                        children.push(format!("{cn} ({:.2}ms)", cd as f64 / 1_000_000.0));
                    }
                }
            };
        }

        if !parents.is_empty() || !children.is_empty() {
            let mut chain = String::new();
            if !parents.is_empty() {
                chain.push_str(&parents.join(" -> "));
                chain.push_str(" -> ");
            }
            chain.push_str(&format!("[{slice_name} ({dur_ms:.2}ms)]"));
            if !children.is_empty() {
                chain.push_str(" -> { ");
                chain.push_str(&children.join(", "));
                chain.push_str(" }");
            }
            out.push_str(&format!("   Call Chain: {chain}\n"));
        }
    }

    // Thread State Breakdown during [ts, ts+dur] strictly matching same app upid.
    let target_utid = slice_utid.or_else(|| {
        if scope_upid > 0 && f.tid > 0 {
            conn.query_row(
                "SELECT utid FROM thread WHERE upid = ?1 AND tid = ?2 LIMIT 1",
                params![scope_upid, f.tid],
                |r| r.get::<_, i64>(0),
            )
            .ok()
        } else {
            None
        }
    });
    if let (Some(utid), true) = (target_utid, slice_ts > 0 && slice_dur > 0) {
        let end_ts = slice_ts.saturating_add(slice_dur);
        let mut run_ns = 0i64;
        let mut runnable_ns = 0i64;
        let mut sleep_ns = 0i64;
        let mut d_ns = 0i64;
        let mut blocked_fns: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();
        let st_sql = if scope_upid > 0 {
            "SELECT ts.ts, ts.dur, ts.state, ts.io_wait, COALESCE(ts.blocked_function, '')
             FROM thread_state ts
             JOIN thread t ON t.utid = ts.utid
             WHERE ts.utid = ?1 AND t.upid = ?4 AND ts.dur > 0
               AND (ts.ts + ts.dur) >= ?2 AND ts.ts <= ?3"
        } else {
            "SELECT ts.ts, ts.dur, ts.state, ts.io_wait, COALESCE(ts.blocked_function, '')
             FROM thread_state ts
             WHERE ts.utid = ?1 AND ts.dur > 0
               AND (ts.ts + ts.dur) >= ?2 AND ts.ts <= ?3"
        };
        if let Ok(mut stmt) = conn.prepare(st_sql) {
            let qres = if scope_upid > 0 {
                stmt.query(params![utid, slice_ts, end_ts, scope_upid])
            } else {
                stmt.query(params![utid, slice_ts, end_ts])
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
                        let ov = ts.saturating_add(d).min(end_ts).saturating_sub(ts.max(slice_ts)).max(0);
                        if st == "Running" {
                            run_ns = run_ns.saturating_add(ov);
                        } else if st == "R" || st == "R+" {
                            runnable_ns = runnable_ns.saturating_add(ov);
                        } else if st == "D" || io_w != 0 {
                            d_ns = d_ns.saturating_add(ov);
                        } else {
                            sleep_ns = sleep_ns.saturating_add(ov);
                        }
                        if !bf.is_empty() && ov > 0 {
                            *blocked_fns.entry(bf).or_insert(0) += ov;
                        }
                    }
                }
            };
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

    // Slice Args (when present).
    if let Some(asid) = slice_arg_set_id {
        let mut arg_pairs: Vec<String> = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT key, COALESCE(string_value, CAST(int_value AS TEXT), CAST(real_value AS TEXT), '')
             FROM args WHERE arg_set_id = ?1 LIMIT 12",
        ) {
            if let Ok(mut rows) = stmt.query(params![asid]) {
                while let Ok(Some(r)) = rows.next() {
                    if let (Ok(k), Ok(v)) = (r.get::<_, String>(0), r.get::<_, String>(1)) {
                        arg_pairs.push(format!("{k}={v}"));
                    }
                }
            };
        }
        if !arg_pairs.is_empty() {
            out.push_str(&format!("   Slice Args: {}\n", arg_pairs.join("; ")));
        }
    }

    // Correlated Nearby Events (±50ms, STRICTLY SAME APP ONLY).
    if scope_upid > 0 && f.ts_ns > 0 {
        let pad: i64 = 50_000_000;
        let w0 = f.ts_ns.saturating_sub(pad);
        let w1 = f.ts_ns.saturating_add(f.dur_ns.max(0)).saturating_add(pad);
        let mut nearby: Vec<String> = Vec::new();

        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts, dur, jank_label FROM frame_timeline
             WHERE upid = ?1 AND upid > 0 AND is_expected = 0
               AND (is_jank = 1 OR jank_type > 1 OR present_type IN ('LATE', 'DROPPED') OR on_time_finish = 0 OR dur > 16666667)
               AND ts >= ?2 AND ts <= ?3
             ORDER BY dur DESC LIMIT 4",
        ) {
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
            };
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT b.ts, b.dur, b.interface_name FROM binder_txns b
             JOIN thread t ON t.utid = b.client_utid
             WHERE b.client_upid = ?1 AND b.client_upid > 0 AND b.is_reply = 0
               AND (b.flags & 1) = 0 AND t.is_main_thread = 1
               AND b.ts >= ?2 AND b.ts <= ?3
             ORDER BY b.dur DESC LIMIT 4",
        ) {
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
            };
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts, dur, name FROM slice
             WHERE upid = ?1 AND upid > 0 AND COALESCE(is_incomplete, 0) = 0
               AND (name LIKE '%GC%' OR name LIKE '%concurrent copying%' OR name LIKE '%CollectorTransition%')
               AND ts >= ?2 AND ts <= ?3
             ORDER BY dur DESC LIMIT 3",
        ) {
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
            };
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts, prio, tag, msg FROM android_logs
             WHERE upid = ?1 AND upid > 0 AND prio >= 5 AND ts >= ?2 AND ts <= ?3
             ORDER BY ts ASC LIMIT 4",
        ) {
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
            };
        }
        if !nearby.is_empty() {
            out.push_str(&format!(
                "   Correlated Nearby Events (±50ms, same app): {}\n",
                nearby.join(" | ")
            ));
        }
    }

    // Recurrence stats (strictly same app + slice name).
    if scope_upid > 0 && !slice_name.is_empty() {
        if let Ok((cnt, tot, avg_d, max_d)) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(dur), 0), COALESCE(AVG(dur), 0), COALESCE(MAX(dur), 0)
             FROM slice
             WHERE upid = ?1 AND upid > 0 AND name = ?2 AND COALESCE(is_incomplete, 0) = 0",
            params![scope_upid, slice_name],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        ) {
            let mut worst_ts: Vec<String> = Vec::new();
            if let Ok(mut stmt) = conn.prepare(
                "SELECT ts FROM slice
                 WHERE upid = ?1 AND upid > 0 AND name = ?2 AND COALESCE(is_incomplete, 0) = 0
                 ORDER BY dur DESC LIMIT 4",
            ) {
                if let Ok(mut rows) = stmt.query(params![scope_upid, slice_name]) {
                    while let Ok(Some(r)) = rows.next() {
                        if let Ok(ts) = r.get::<_, i64>(0) {
                            worst_ts.push(fmt_rel_time(ts, base_ts));
                        }
                    }
                };
            }
            if cnt > 1 {
                out.push_str(&format!(
                    "   Recurrence: count={cnt} | total={:.2} ms | avg={:.2} ms | max={:.2} ms | worst_at=[{}]\n",
                    tot as f64 / 1_000_000.0,
                    avg_d / 1_000_000.0,
                    max_d as f64 / 1_000_000.0,
                    worst_ts.join(", ")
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

    let write_group = |buf: &mut String,
                       score: u8,
                       label: &str,
                       upid: i64,
                       items: &[&crate::models::BugFinding]| {
        let meta = proc_meta.get(&upid);
        let pid = meta.map(|m| m.pid).unwrap_or(0);
        buf.push_str("############################################################\n");
        if pid > 0 {
            buf.push_str(&format!("APP: {label} (PID {pid})\n"));
        } else {
            buf.push_str(&format!("APP: {label}\n"));
        }
        buf.push_str("############################################################\n\n");
        write_app_executive_profile(buf, conn, meta, upid, trace_name, dur_s, score, items);
        write_prioritized_checklist(buf, items);
        buf.push_str("DEEP DETAILED FINDINGS\n");
        buf.push_str("------------------------------------------------------------\n");
        for (i, f) in items.iter().enumerate() {
            write_deep_finding(buf, conn, i, f, upid, base_ts);
        }
    };

    if groups_app.is_empty() && (!use_sys || groups_sys.is_empty()) {
        out.push_str("No app-attributed bugs were detected in this trace.\n");
    } else {
        for ((score, label, upid), items) in &groups_app {
            write_group(&mut out, *score, label, *upid, items);
        }
        if use_sys {
            for ((score, label, upid), items) in &groups_sys {
                write_group(&mut out, *score, label, *upid, items);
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
    let proc_meta = load_process_export_meta(conn);
    let trace_name = opts.trace_name.as_deref().unwrap_or("trace.perfetto-trace");
    let base_ts = summary.map(|s| s.start_ts_ns).unwrap_or(0);
    let dur_s = summary.map(|s| s.duration_ms / 1000.0).unwrap_or(0.0);

    let target = opts.target_upid.or(report.target_upid).filter(|&u| u > 0);
    let target_meta = target.and_then(|u| proc_meta.get(&u));
    let app_label = match target_meta {
        Some(m) => {
            if !m.pkg.is_empty() {
                m.pkg.clone()
            } else {
                m.disp.clone()
            }
        }
        None => String::from("Selected App"),
    };

    // Double-assert strict isolation: NEVER include upid=0, None, or another app.
    let filtered: Vec<&crate::models::BugFinding> = match target {
        Some(u) => report
            .findings
            .iter()
            .filter(|f| f.upid == Some(u))
            .collect(),
        None => report.findings.iter().collect(),
    };

    let (crit, high, med, low) = severity_breakdown(&filtered);
    let app_score = if filtered.is_empty() {
        100
    } else {
        target
            .and_then(|u| report.app_health_scores.iter().find(|h| h.upid == u))
            .map(|h| h.health_score)
            .unwrap_or_else(|| {
                crate::analyzer::bug_finder::compute_health_score(crit, high, med, low)
            })
    };

    let mut out = String::with_capacity(24 * 1024);
    out.push_str("============================================================\n");
    out.push_str("PT BUG FINDER — SELECTED APP DEEP DIAGNOSTIC REPORT\n");
    out.push_str("============================================================\n");
    if filtered.is_empty() && target.is_some() {
        out.push_str(&format!(
            "0 bugs detected for {app_label} (Health: 100/100)\n"
        ));
    }
    out.push_str("============================================================\n\n");

    write_app_executive_profile(
        &mut out,
        conn,
        target_meta,
        target.unwrap_or(0),
        trace_name,
        dur_s,
        app_score,
        &filtered,
    );

    if filtered.is_empty() {
        if let Some(u) = target {
            write_same_app_error_logs(&mut out, conn, u, base_ts);
        }
        return out;
    }

    write_prioritized_checklist(&mut out, &filtered);

    out.push_str("DEEP DETAILED FINDINGS\n");
    out.push_str("------------------------------------------------------------\n");
    let scope_upid = target.unwrap_or(0);
    for (i, f) in filtered.iter().enumerate() {
        write_deep_finding(&mut out, conn, i, f, scope_upid, base_ts);
    }

    if let Some(u) = target {
        write_same_app_error_logs(&mut out, conn, u, base_ts);
    } else {
        let mut err_logs = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts, prio, tag, msg FROM android_logs
             WHERE prio >= 5 ORDER BY ts ASC LIMIT 40",
        ) {
            if let Ok(mut rows) = stmt.query([]) {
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
            out.push_str("CORRELATED LOGCAT WARNINGS & ERRORS (prio >= 5)\n");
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
    out
}

fn write_same_app_error_logs(out: &mut String, conn: &Connection, upid: i64, base_ts: i64) {
    if upid <= 0 {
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
