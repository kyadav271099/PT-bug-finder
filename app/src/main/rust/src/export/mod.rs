//! Copy & Export engine supporting clipboard payloads and streaming POSIX FD writes
//! for AI Fix Prompts, Markdown Engineering Reports, standalone interactive HTML reports,
//! structured JSON bundles, RFC-4180 CSV exports, and trimmed ±2s Bug Context Packs.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::unix::io::FromRawFd;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::db::query_max_slice_dur;
use crate::models::{AnalysisReport, EngineError, EngineResult, PivotRequest, TraceSummary};
use crate::query::{compute_pivot, run_sql};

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportOptions {
    pub format: ExportFormat,
    #[serde(default)]
    pub dataset: String, // "bugs" | "sql" | "pivot" | "jank_frames" | "logcat"
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default)]
    pub pivot_config: Option<PivotRequest>,
    #[serde(default)]
    pub ai_diagnosis: Option<String>,
    #[serde(default, alias = "targetUpid")]
    pub target_upid: Option<i64>,
    #[serde(default, alias = "includeSystem")]
    pub include_system: bool,
    #[serde(default, alias = "traceName")]
    pub trace_name: Option<String>,
    #[serde(default)]
    pub focus_ts_start_ns: Option<i64>,
    #[serde(default)]
    pub focus_ts_end_ns: Option<i64>,
    #[serde(default)]
    pub as_markdown: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub ok: bool,
    pub format: String,
    pub bytes_written: u64,
    #[serde(default)]
    pub error: Option<String>,
}

/// Generates a clipboard-ready payload string directly in memory.
pub fn generate_copy_payload(
    conn: &Connection,
    summary: Option<&TraceSummary>,
    report: &AnalysisReport,
    opts: &ExportOptions,
) -> EngineResult<String> {
    match opts.format {
        ExportFormat::AiPrompt => Ok(render_ai_prompt(summary, report, opts)),
        ExportFormat::MarkdownReport => Ok(render_markdown_report(summary, report, opts)),
        ExportFormat::HtmlReport => Ok(render_html_report(summary, report, opts)),
        ExportFormat::JsonBundle => render_json_bundle(summary, report, opts),
        ExportFormat::Csv => render_csv(conn, report, opts),
        ExportFormat::TrimmedContextPack => render_trimmed_context_pack(conn, summary, report, opts),
        ExportFormat::AllAppsBugsTxt => Ok(render_all_apps_bugs_txt(conn, summary, report, opts)),
        ExportFormat::SelectedAppBugsTxt => {
            Ok(render_selected_app_bugs_txt(conn, summary, report, opts))
        }
    }
}

/// Streams formatted export output directly to a detached Android SAF file descriptor (`out_fd`).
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
    let payload = generate_copy_payload(conn, summary, report, opts)?;
    // SAFETY: Caller detached `out_fd` ownership from Android ParcelFileDescriptor.
    let file = unsafe { File::from_raw_fd(out_fd) };
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let bytes = payload.as_bytes();
    writer.write_all(bytes)?;
    writer.flush()?;

    Ok(ExportResult {
        ok: true,
        format: format!("{:?}", opts.format),
        bytes_written: bytes.len() as u64,
        error: None,
    })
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
                 FROM frame_timeline WHERE is_expected = 0 AND jank_type != 0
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

fn load_process_export_meta(
    conn: &Connection,
) -> std::collections::HashMap<i64, (i32, String, String, bool)> {
    let mut map = std::collections::HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT upid, pid, COALESCE(package_name, ''), COALESCE(name, ''), is_android_app FROM process",
    ) {
        if let Ok(mut rows) = stmt.query([]) {
            while let Ok(Some(r)) = rows.next() {
                if let (Ok(upid), Ok(pid), Ok(pkg), Ok(name), Ok(is_app)) = (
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
                    map.insert(upid, (pid, pkg, disp, is_app != 0));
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

/// Plain-text report of bugs across all detected Android apps (or all processes if
/// `opts.include_system` is set or no Android app processes exist in the trace).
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
        let (_pid, pkg, disp, is_app) = proc_meta
            .get(&upid)
            .cloned()
            .unwrap_or((0, f.package_name.clone(), f.package_name.clone(), false));
        let label = if !pkg.is_empty() {
            pkg
        } else if !disp.is_empty() {
            disp
        } else {
            format!("upid_{upid}")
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
    let mut out = String::with_capacity(16 * 1024);
    out.push_str("============================================================\n");
    out.push_str("PT BUG FINDER — ALL ANDROID APPS BUG REPORT\n");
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
        let pid = proc_meta.get(&upid).map(|m| m.0).unwrap_or(0);
        buf.push_str("------------------------------------------------------------\n");
        if pid > 0 {
            buf.push_str(&format!("APP: {label} (PID {pid})\n"));
        } else {
            buf.push_str(&format!("APP: {label}\n"));
        }
        buf.push_str(&format!(
            "Health Score: {score}/100 | Bugs Found: {}\n",
            items.len()
        ));
        buf.push_str("------------------------------------------------------------\n");
        for (i, f) in items.iter().enumerate() {
            let rel = fmt_rel_time(f.ts_ns, base_ts);
            let dur_ms = f.dur_ns.max(0) as f64 / 1_000_000.0;
            buf.push_str(&format!(
                "{}. [{}][{}] {} ({})\n",
                i + 1,
                f.id,
                f.severity.as_str(),
                f.title,
                f.category
            ));
            buf.push_str(&format!(
                "   Time: {rel} | Dur: {dur_ms:.2} ms | Thread: {} (tid {})\n",
                f.thread_name, f.tid
            ));
            buf.push_str(&format!("   Evidence: {}\n", f.evidence_summary));
            buf.push_str(&format!("   Root Cause: {}\n", f.root_cause));
            buf.push_str(&format!("   Fix: {}\n\n", f.improvement_action));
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

/// Plain-text report scoped to a single selected Android app with prioritized checklist
/// and correlated error/warning logcat entries (`prio >= 5`).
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
    let (app_label, app_pid) = match target.and_then(|u| proc_meta.get(&u)) {
        Some((pid, pkg, disp, _)) => (
            if !pkg.is_empty() {
                pkg.clone()
            } else {
                disp.clone()
            },
            *pid,
        ),
        None => (String::from("Selected App"), 0),
    };

    let filtered: Vec<&crate::models::BugFinding> = match target {
        Some(u) => report
            .findings
            .iter()
            .filter(|f| f.upid == Some(u))
            .collect(),
        None => report.findings.iter().collect(),
    };

    let app_score = target
        .and_then(|u| report.app_health_scores.iter().find(|h| h.upid == u))
        .map(|h| h.health_score)
        .unwrap_or(report.health_score);

    let mut out = String::with_capacity(12 * 1024);
    out.push_str("============================================================\n");
    out.push_str("PT BUG FINDER — SELECTED APP BUG REPORT\n");
    out.push_str("============================================================\n");
    out.push_str(&format!("Trace: {trace_name} | Duration: {dur_s:.2}s\n"));
    if app_pid > 0 {
        out.push_str(&format!("App: {app_label} (PID {app_pid})\n"));
    } else {
        out.push_str(&format!("App: {app_label}\n"));
    }
    out.push_str(&format!(
        "Health Score: {app_score}/100 | Findings: {}\n",
        filtered.len()
    ));
    out.push_str("============================================================\n\n");

    let app_improvements =
        crate::analyzer::bug_finder::build_top_improvements_from_refs(&filtered);
    if !app_improvements.is_empty() {
        out.push_str("TOP PRIORITIZED IMPROVEMENT CHECKLIST\n");
        out.push_str("------------------------------------------------------------\n");
        for item in &app_improvements {
            out.push_str(&format!(
                "[ ] #{} [{}] {} ({} hits, {:.1} ms total)\n    Action: {}\n",
                item.rank,
                item.priority.as_str(),
                item.title,
                item.finding_count,
                item.total_impact_ms,
                item.action
            ));
        }
        out.push('\n');
    }

    out.push_str("DETAILED FINDINGS\n");
    out.push_str("------------------------------------------------------------\n");
    if filtered.is_empty() {
        out.push_str("No bugs matched the selected app filter.\n\n");
    } else {
        for (i, f) in filtered.iter().enumerate() {
            let rel = fmt_rel_time(f.ts_ns, base_ts);
            let dur_ms = f.dur_ns.max(0) as f64 / 1_000_000.0;
            out.push_str(&format!(
                "{}. [{}][{}] {} ({})\n",
                i + 1,
                f.id,
                f.severity.as_str(),
                f.title,
                f.category
            ));
            out.push_str(&format!(
                "   Time: {rel} | Dur: {dur_ms:.2} ms | Thread: {} (tid {})\n",
                f.thread_name, f.tid
            ));
            out.push_str(&format!("   Evidence: {}\n", f.evidence_summary));
            out.push_str(&format!("   Root Cause: {}\n", f.root_cause));
            out.push_str(&format!("   Fix: {}\n\n", f.improvement_action));
        }
    }

    // Correlated error/warning Android logcat lines (`prio >= 5`).
    let mut err_logs = Vec::new();
    if let Some(u) = target {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts, prio, tag, msg FROM android_logs
             WHERE upid = ?1 AND prio >= 5
             ORDER BY ts ASC LIMIT 40",
        ) {
            if let Ok(mut rows) = stmt.query(params![u]) {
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
    } else if let Ok(mut stmt) = conn.prepare(
        "SELECT ts, prio, tag, msg FROM android_logs
         WHERE prio >= 5
         ORDER BY ts ASC LIMIT 40",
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
    out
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
