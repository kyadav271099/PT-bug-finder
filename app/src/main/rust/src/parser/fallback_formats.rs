//! Streaming fallback decoders for Android Systrace HTML, raw ftrace text, and Chrome Trace JSON.

use crate::db::IngestSink;
use crate::models::{
    CounterRecord, EngineResult, ParseProgress, SliceRecord, ThreadStateKind, ThreadStateRecord,
};
use regex::Regex;
use serde_json::Value;

#[derive(Default)]
pub(crate) struct OpenSlice {
    track_id: i64,
    ts: i64,
    name_id: u32,
    category_id: u32,
    depth: i32,
    parent_id: Option<i64>,
    utid: i64,
    upid: i64,
}

/// Parses raw Android ftrace text or Systrace HTML (extracting embedded trace-data `<script>` blocks).
pub fn parse_systrace_or_ftrace<R: std::io::BufRead>(
    reader: R,
    is_html: bool,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<()> {
    let ftrace_re = Regex::new(
        r"^\s*(.+?)-(\d+)\s+\(\s*(\d+|-+)\)\s+\[(\d+)\]\s+\S+\s+(\d+\.\d+):\s+([a-zA-Z0-9_]+):\s*(.*)$",
    )
    .map_err(|e| crate::models::EngineError::Internal(e.to_string()))?;

    let mut in_trace_block = !is_html;
    let mut stacks: ahash::AHashMap<i64, Vec<OpenSlice>> = ahash::AHashMap::new();
    let mut last_sched: ahash::AHashMap<i32, (i64, i64, i32)> = ahash::AHashMap::new();
    let mut line = String::with_capacity(512);
    let mut line_counter: u64 = 0;

    let mut reader = reader;
    loop {
        if progress.is_cancelled() {
            return Err(crate::models::EngineError::Cancelled);
        }
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        progress.bytes_read.fetch_add(bytes as u64, std::sync::atomic::Ordering::Relaxed);
        line_counter += 1;
        if line_counter % 4000 == 0 {
            sink.flush_if_needed()?;
        }

        let trimmed = line.trim();
        if is_html {
            if trimmed.contains("class=\"trace-data\"") {
                in_trace_block = true;
                continue;
            }
            if in_trace_block && trimmed.starts_with("</script>") {
                in_trace_block = false;
                continue;
            }
            if !in_trace_block {
                continue;
            }
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let caps = match ftrace_re.captures(trimmed) {
            Some(c) => c,
            None => continue,
        };

        let comm = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        let tid = caps.get(2).and_then(|m| m.as_str().parse::<i32>().ok()).unwrap_or(0);
        let tgid = caps
            .get(3)
            .and_then(|m| m.as_str().parse::<i32>().ok())
            .unwrap_or(tid);
        let cpu = caps.get(4).and_then(|m| m.as_str().parse::<i32>().ok()).unwrap_or(0);
        let ts_sec = caps.get(5).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
        let ts_ns = (ts_sec * 1_000_000_000.0) as i64;
        let event = caps.get(6).map(|m| m.as_str()).unwrap_or("");
        let payload = caps.get(7).map(|m| m.as_str()).unwrap_or("");

        let upid = sink.ensure_process(tgid, comm, comm);
        let utid = sink.ensure_thread(tid, upid, comm);
        sink.observe_ts(ts_ns);
        progress.packets_parsed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        match event {
            "tracing_mark_write" => {
                handle_atrace_line(payload, ts_ns, upid, utid, comm, sink, &mut stacks)?;
            }
            "sched_switch" => {
                let next_pid = parse_kv_i32(payload, "next_pid=").unwrap_or(0);
                let next_prio = parse_kv_i32(payload, "next_prio=").unwrap_or(120);
                let next_comm = parse_kv_str(payload, "next_comm=").unwrap_or("");
                let prev_state_str = parse_kv_str(payload, "prev_state=").unwrap_or("S");
                let prev_state = match prev_state_str.chars().next() {
                    Some('R') => ThreadStateKind::Runnable,
                    Some('D') => ThreadStateKind::UninterruptibleSleep,
                    Some('S') => ThreadStateKind::Sleeping,
                    Some('T') => ThreadStateKind::Stopped,
                    Some('X') | Some('Z') => ThreadStateKind::Dead,
                    _ => ThreadStateKind::Sleeping,
                };
                if let Some((prev_ts, prev_utid, prev_prio)) = last_sched.remove(&cpu) {
                    let dur = (ts_ns - prev_ts).max(0);
                    if dur > 0 {
                        let st_id = sink.arena.intern(prev_state.as_str());
                        sink.push_sched(crate::models::SchedRecord {
                            ts: prev_ts,
                            dur,
                            cpu,
                            utid: prev_utid,
                            end_state_id: st_id,
                            prio: prev_prio,
                        })?;
                        sink.push_thread_state(ThreadStateRecord {
                            ts: prev_ts,
                            dur,
                            utid: prev_utid,
                            cpu,
                            state: ThreadStateKind::Running,
                            io_wait: if prev_state == ThreadStateKind::UninterruptibleSleep { 1 } else { 0 },
                            blocked_function_id: 0,
                            waker_utid: None,
                        })?;
                    }
                }
                let next_upid = sink.ensure_process(next_pid, next_comm, next_comm);
                let next_utid = sink.ensure_thread(next_pid, next_upid, next_comm);
                last_sched.insert(cpu, (ts_ns, next_utid, next_prio));
            }
            "cpu_frequency" => {
                if let Some(state_val) = parse_kv_i64(payload, "state=") {
                    let target_cpu = parse_kv_i32(payload, "cpu_id=").unwrap_or(cpu);
                    let track_id = sink.ensure_counter_track(
                        &format!("CPU {target_cpu} Frequency"),
                        None,
                        None,
                        "kHz",
                    );
                    sink.push_counter(CounterRecord {
                        ts: ts_ns,
                        track_id,
                        value: state_val as f64,
                        arg_set_id: None,
                    })?;
                }
            }
            _ => {}
        }
    }

    // Record dangling open slices with dur = 0 and is_incomplete = true (never fabricate EOF spans).
    for (_, mut stack) in stacks {
        while let Some(open) = stack.pop() {
            let sid = sink.next_slice_id();
            sink.push_slice(SliceRecord {
                id: sid,
                track_id: open.track_id,
                ts: open.ts,
                dur: 0,
                depth: open.depth,
                name_id: open.name_id,
                category_id: open.category_id,
                arg_set_id: None,
                parent_id: open.parent_id,
                utid: Some(open.utid),
                upid: Some(open.upid),
                self_dur: 0,
                is_incomplete: true,
            })?;
        }
    }

    sink.flush_all()?;
    Ok(())
}

/// Parses Chrome Trace Event JSON format (`{ "traceEvents": [...] }` or `[...]`).
pub fn parse_chrome_trace_json(
    data: &[u8],
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<()> {
    let root: Value = serde_json::from_slice(data)?;
    let events = match &root {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(obj) => obj
            .get("traceEvents")
            .and_then(|v| v.as_array())
            .map(|v| v.as_slice())
            .unwrap_or(&[]),
        _ => &[],
    };

    let mut stacks: ahash::AHashMap<i64, Vec<OpenSlice>> = ahash::AHashMap::new();
    for (idx, ev) in events.iter().enumerate() {
        if idx % 2048 == 0 && progress.is_cancelled() {
            return Err(crate::models::EngineError::Cancelled);
        }
        let ph = ev.get("ph").and_then(|v| v.as_str()).unwrap_or("");
        let name = ev.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let cat = ev.get("cat").and_then(|v| v.as_str()).unwrap_or("chrome");
        let pid = ev.get("pid").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let tid = ev.get("tid").and_then(|v| v.as_i64()).unwrap_or(pid as i64) as i32;
        let ts_us = ev.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let ts_ns = (ts_us * 1_000.0) as i64;
        let dur_ns = (ev.get("dur").and_then(|v| v.as_f64()).unwrap_or(0.0) * 1_000.0) as i64;

        let upid = sink.ensure_process(pid, "", "");
        let utid = sink.ensure_thread(tid, upid, "");
        sink.observe_ts(ts_ns);
        progress.packets_parsed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        match ph {
            "M" => {
                if name == "process_name" {
                    if let Some(pn) = ev.get("args").and_then(|a| a.get("name")).and_then(|v| v.as_str()) {
                        sink.update_process_name(upid, pn);
                    }
                } else if name == "thread_name" {
                    if let Some(tn) = ev.get("args").and_then(|a| a.get("name")).and_then(|v| v.as_str()) {
                        sink.update_thread_name(utid, tn);
                    }
                }
            }
            "X" => {
                let track_id = sink.ensure_thread_track(utid, upid, "");
                let name_id = sink.arena.intern(name);
                let cat_id = sink.arena.intern(cat);
                sink.observe_ts(ts_ns + dur_ns);
                let sid = sink.next_slice_id();
                sink.push_slice(SliceRecord {
                    id: sid,
                    track_id,
                    ts: ts_ns,
                    dur: dur_ns.max(0),
                    depth: 0,
                    name_id,
                    category_id: cat_id,
                    arg_set_id: None,
                    parent_id: None,
                    utid: Some(utid),
                    upid: Some(upid),
                    self_dur: dur_ns.max(0),
                    is_incomplete: false,
                })?;
            }
            "B" => {
                let track_id = sink.ensure_thread_track(utid, upid, "");
                let stack = stacks.entry(utid).or_default();
                let depth = stack.len() as i32;
                let name_id = sink.arena.intern(name);
                let cat_id = sink.arena.intern(cat);
                stack.push(OpenSlice {
                    track_id,
                    ts: ts_ns,
                    name_id,
                    category_id: cat_id,
                    depth,
                    parent_id: None,
                    utid,
                    upid,
                });
            }
            "E" => {
                if let Some(open) = stacks.get_mut(&utid).and_then(|s| s.pop()) {
                    let dur = (ts_ns - open.ts).max(0);
                    let sid = sink.next_slice_id();
                    sink.push_slice(SliceRecord {
                        id: sid,
                        track_id: open.track_id,
                        ts: open.ts,
                        dur,
                        depth: open.depth,
                        name_id: open.name_id,
                        category_id: open.category_id,
                        arg_set_id: None,
                        parent_id: open.parent_id,
                        utid: Some(open.utid),
                        upid: Some(open.upid),
                        self_dur: dur,
                        is_incomplete: false,
                    })?;
                }
            }
            "C" => {
                if let Some(args) = ev.get("args").and_then(|a| a.as_object()) {
                    for (k, v) in args {
                        if let Some(num) = v.as_f64() {
                            let label = if name.is_empty() {
                                k.clone()
                            } else {
                                format!("{name}.{k}")
                            };
                            let track_id = sink.ensure_counter_track(&label, Some(upid), None, "");
                            sink.push_counter(CounterRecord {
                                ts: ts_ns,
                                track_id,
                                value: num,
                                arg_set_id: None,
                            })?;
                        }
                    }
                }
            }
            "I" | "i" => {
                let track_id = sink.ensure_thread_track(utid, upid, "");
                let name_id = sink.arena.intern(name);
                let cat_id = sink.arena.intern(cat);
                let sid = sink.next_slice_id();
                sink.push_slice(SliceRecord {
                    id: sid,
                    track_id,
                    ts: ts_ns,
                    dur: 0,
                    depth: 0,
                    name_id,
                    category_id: cat_id,
                    arg_set_id: None,
                    parent_id: None,
                    utid: Some(utid),
                    upid: Some(upid),
                    self_dur: 0,
                    is_incomplete: false,
                })?;
            }
            _ => {}
        }

        if idx % 4000 == 0 {
            sink.flush_if_needed()?;
        }
    }

    progress
        .bytes_read
        .store(data.len() as u64, std::sync::atomic::Ordering::Relaxed);
    sink.flush_all()?;
    Ok(())
}

pub(crate) fn handle_atrace_line(
    buf: &str,
    ts_ns: i64,
    upid: i64,
    utid: i64,
    thread_name: &str,
    sink: &mut IngestSink<'_>,
    stacks: &mut ahash::AHashMap<i64, Vec<OpenSlice>>,
) -> EngineResult<()> {
    let mut parts = buf.split('|');
    let phase = match parts.next() {
        Some(p) if !p.is_empty() => p.as_bytes()[0],
        _ => return Ok(()),
    };
    let _pid = parts.next();

    match phase {
        b'B' => {
            let name = parts.next().unwrap_or("");
            let track_id = sink.ensure_thread_track(utid, upid, thread_name);
            let name_id = sink.arena.intern(name);
            let cat_id = sink.arena.intern("atrace");
            let stack = stacks.entry(utid).or_default();
            let depth = stack.len() as i32;
            stack.push(OpenSlice {
                track_id,
                ts: ts_ns,
                name_id,
                category_id: cat_id,
                depth,
                parent_id: None,
                utid,
                upid,
            });
        }
        b'E' => {
            if let Some(open) = stacks.get_mut(&utid).and_then(|s| s.pop()) {
                let dur = (ts_ns - open.ts).max(0);
                let sid = sink.next_slice_id();
                sink.push_slice(SliceRecord {
                    id: sid,
                    track_id: open.track_id,
                    ts: open.ts,
                    dur,
                    depth: open.depth,
                    name_id: open.name_id,
                    category_id: open.category_id,
                    arg_set_id: None,
                    parent_id: open.parent_id,
                    utid: Some(open.utid),
                    upid: Some(open.upid),
                    self_dur: dur,
                    is_incomplete: false,
                })?;
            }
        }
        b'I' => {
            let name = parts.next().unwrap_or("");
            let track_id = sink.ensure_thread_track(utid, upid, thread_name);
            let name_id = sink.arena.intern(name);
            let cat_id = sink.arena.intern("atrace");
            let sid = sink.next_slice_id();
            sink.push_slice(SliceRecord {
                id: sid,
                track_id,
                ts: ts_ns,
                dur: 0,
                depth: stacks.get(&utid).map(|s| s.len() as i32).unwrap_or(0),
                name_id,
                category_id: cat_id,
                arg_set_id: None,
                parent_id: None,
                utid: Some(utid),
                upid: Some(upid),
                self_dur: 0,
                is_incomplete: false,
            })?;
        }
        b'C' => {
            let name = parts.next().unwrap_or("");
            let value = parts.next().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
            let track_id = sink.ensure_counter_track(name, Some(upid), None, "");
            sink.push_counter(CounterRecord {
                ts: ts_ns,
                track_id,
                value,
                arg_set_id: None,
            })?;
        }
        b'S' | b'F' => {
            let name = parts.next().unwrap_or("");
            let cookie = parts.next().unwrap_or("0");
            let track_name = format!("{name} (async {cookie})");
            let track_id = sink.ensure_async_track(&track_name, Some(upid));
            if phase == b'S' {
                let name_id = sink.arena.intern(name);
                let cat_id = sink.arena.intern("atrace_async");
                let key = -(track_id.abs().saturating_add(1));
                stacks.entry(key).or_default().push(OpenSlice {
                    track_id,
                    ts: ts_ns,
                    name_id,
                    category_id: cat_id,
                    depth: 0,
                    parent_id: None,
                    utid,
                    upid,
                });
            } else {
                let key = -(track_id.abs().saturating_add(1));
                if let Some(open) = stacks.get_mut(&key).and_then(|s| s.pop()) {
                    let dur = (ts_ns - open.ts).max(0);
                    let sid = sink.next_slice_id();
                    sink.push_slice(SliceRecord {
                        id: sid,
                        track_id: open.track_id,
                        ts: open.ts,
                        dur,
                        depth: 0,
                        name_id: open.name_id,
                        category_id: open.category_id,
                        arg_set_id: None,
                        parent_id: None,
                        utid: Some(open.utid),
                        upid: Some(open.upid),
                        self_dur: dur,
                        is_incomplete: false,
                    })?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_kv_str<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let idx = s.find(key)?;
    let rest = &s[idx + key.len()..];
    let end = rest.find(' ').unwrap_or(rest.len());
    Some(&rest[..end])
}

fn parse_kv_i64(s: &str, key: &str) -> Option<i64> {
    parse_kv_str(s, key)?.parse::<i64>().ok()
}

fn parse_kv_i32(s: &str, key: &str) -> Option<i32> {
    parse_kv_str(s, key)?.parse::<i32>().ok()
}
