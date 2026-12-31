//! Flamegraph, Call-Tree, and ART Heap Dominator Aggregator matching `ui.perfetto.dev`
//! (cumulative, self, count, search highlighting, and `P:` pivot filtering).

use ahash::{AHashMap, AHashSet};
use rusqlite::{params, Connection};

use crate::models::{EngineResult, FlamegraphNode, FlamegraphRequest, FlamegraphResult};

struct TreeNode {
    name: String,
    children: AHashMap<String, usize>,
    cumulative: f64,
    self_val: f64,
    count: u64,
}

pub fn build_flamegraph(conn: &Connection, req: &FlamegraphRequest) -> EngineResult<FlamegraphResult> {
    let max_depth = req.max_depth.clamp(1, 128);
    let search_q = req
        .search
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let pivot_q = req
        .pivot
        .as_deref()
        .map(|s| s.trim().trim_start_matches("P:").trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let (unit, root_label, stacks): (&'static str, &'static str, Vec<(Vec<String>, f64, f64, u64)>) =
        match req.source.as_str() {
            "heap_dominator" => ("bytes", "(root)", collect_heap_dominator_stacks(conn, req.upid)?),
            "callstack" | "heapprofd" => ("bytes", "(root)", collect_callstack_stacks(conn, req)?),
            _ => {
                let (label, s) = collect_slice_calltree_stacks_with_fallback(conn, req)?;
                ("ms", label, s)
            }
        };

    let mut arena: Vec<TreeNode> = vec![TreeNode {
        name: String::from(root_label),
        children: AHashMap::new(),
        cumulative: 0.0,
        self_val: 0.0,
        count: 0,
    }];

    for (frames, cum_val, self_val, count) in stacks {
        if frames.is_empty() || cum_val <= 0.0 {
            continue;
        }
        // Apply `P:` pivot filter: keep only stacks containing matching frame and root from match.
        let effective: &[String] = if let Some(ref piv) = pivot_q {
            match frames.iter().position(|f| f.to_ascii_lowercase().contains(piv)) {
                Some(idx) => &frames[idx..],
                None => continue,
            }
        } else {
            &frames
        };

        let mut curr = 0usize;
        arena[0].cumulative += cum_val;
        arena[0].count = arena[0].count.saturating_add(count);

        let depth_cap = effective.len().min(max_depth);
        for (i, frame) in effective.iter().take(depth_cap).enumerate() {
            let next_idx = if let Some(&idx) = arena[curr].children.get(frame) {
                idx
            } else {
                let idx = arena.len();
                arena.push(TreeNode {
                    name: frame.clone(),
                    children: AHashMap::new(),
                    cumulative: 0.0,
                    self_val: 0.0,
                    count: 0,
                });
                arena[curr].children.insert(frame.clone(), idx);
                idx
            };
            arena[next_idx].cumulative += cum_val;
            arena[next_idx].count = arena[next_idx].count.saturating_add(count);
            if i + 1 == depth_cap {
                arena[next_idx].self_val += self_val;
            }
            curr = next_idx;
        }
    }

    let total_value = arena[0].cumulative.max(0.0);
    let mut nodes: Vec<FlamegraphNode> = Vec::with_capacity(arena.len());

    fn layout_dfs(
        arena: &[TreeNode],
        idx: usize,
        parent_out_id: i32,
        depth: u16,
        x_start: f32,
        total: f64,
        search_q: &Option<String>,
        out: &mut Vec<FlamegraphNode>,
    ) {
        let node = &arena[idx];
        let x_width = if total > 0.0 {
            (node.cumulative / total) as f32
        } else {
            0.0
        };
        if depth > 0 && x_width < 0.0005 {
            return;
        }
        let my_id = out.len() as u32;
        let matched = match search_q {
            Some(q) => node.name.to_ascii_lowercase().contains(q),
            None => false,
        };
        out.push(FlamegraphNode {
            id: my_id,
            parent_id: parent_out_id,
            depth,
            name: node.name.clone(),
            cumulative_value: node.cumulative,
            self_value: node.self_val,
            count: node.count,
            x_start,
            x_width,
            matched_search: matched,
        });

        let mut sorted_children: Vec<usize> = node.children.values().copied().collect();
        sorted_children.sort_by(|&a, &b| arena[b].cumulative.total_cmp(&arena[a].cumulative));

        let mut child_x = x_start;
        for c_idx in sorted_children {
            let cw = if total > 0.0 {
                (arena[c_idx].cumulative / total) as f32
            } else {
                0.0
            };
            layout_dfs(
                arena,
                c_idx,
                my_id as i32,
                depth.saturating_add(1),
                child_x,
                total,
                search_q,
                out,
            );
            child_x += cw;
        }
    }

    layout_dfs(&arena, 0, -1, 0, 0.0, total_value, &search_q, &mut nodes);

    Ok(FlamegraphResult {
        source: req.source.clone(),
        unit: unit.to_string(),
        total_value,
        nodes,
    })
}

fn collect_slice_calltree_stacks_with_fallback(
    conn: &Connection,
    req: &FlamegraphRequest,
) -> EngineResult<(&'static str, Vec<(Vec<String>, f64, f64, u64)>)> {
    let mut stacks = query_slice_calltree_stacks(conn, req.upid, req.utid, req.ts_start, req.ts_end)?;
    if stacks.len() > 1 {
        return Ok(("(root)", stacks));
    }
    // Widen automatically to full trace bounds for the selected app if the narrow window was empty.
    if req.upid.is_some() && (req.ts_start.is_some() || req.ts_end.is_some() || req.utid.is_some()) {
        stacks = query_slice_calltree_stacks(conn, req.upid, None, None, None)?;
        if stacks.len() > 1 {
            return Ok(("(root)", stacks));
        }
    }
    // Final fallback when the selected app genuinely has 0 slices: show global trace slices clearly labeled.
    if stacks.len() <= 1 && req.upid.is_some() {
        let global = query_slice_calltree_stacks(conn, None, None, None, None)?;
        if !global.is_empty() {
            return Ok(("All Trace Slices (selected app has 0 slices)", global));
        }
    }
    Ok(("(root)", stacks))
}

fn query_slice_calltree_stacks(
    conn: &Connection,
    upid: Option<i64>,
    utid: Option<i64>,
    ts_start: Option<i64>,
    ts_end: Option<i64>,
) -> EngineResult<Vec<(Vec<String>, f64, f64, u64)>> {
    let mut conds = vec!["s.dur > 0".to_string()];
    if let (Some(ts0), Some(ts1)) = (ts_start, ts_end) {
        let max_dur = crate::db::query_max_slice_dur(conn);
        let lookback = ts0.saturating_sub(max_dur);
        conds.push(format!(
            "s.ts >= {lookback} AND s.ts <= {ts1} AND (s.ts + s.dur) >= {ts0}"
        ));
    }
    if let Some(u) = upid {
        conds.push(format!("s.upid = {u}"));
    }
    if let Some(t) = utid {
        conds.push(format!("s.utid = {t}"));
    }

    let sql = format!(
        "SELECT s.id, s.parent_id, s.name, s.self_dur
         FROM slice s
         WHERE {}
         LIMIT 50000",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut nodes: AHashMap<i64, (Option<i64>, String, i64)> = AHashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let parent: Option<i64> = r.get(1)?;
        let name: String = r.get(2)?;
        let self_dur: i64 = r.get(3)?;
        nodes.insert(id, (parent, name, self_dur.max(0)));
    }

    let mut stacks = Vec::new();
    for (&id, &(_, _, self_dur)) in &nodes {
        if self_dur <= 0 {
            continue;
        }
        let mut chain = Vec::new();
        let mut curr = Some(id);
        let mut guard = 0usize;
        while let Some(cid) = curr {
            if guard > 96 {
                break;
            }
            guard += 1;
            if let Some((parent, name, _)) = nodes.get(&cid) {
                chain.push(name.clone());
                curr = *parent;
            } else {
                break;
            }
        }
        chain.reverse();
        let ms = self_dur as f64 / 1_000_000.0;
        stacks.push((chain, ms, ms, 1));
    }
    Ok(stacks)
}

fn collect_callstack_stacks(
    conn: &Connection,
    req: &FlamegraphRequest,
) -> EngineResult<Vec<(Vec<String>, f64, f64, u64)>> {
    let mut conds = Vec::new();
    if let Some(upid) = req.upid {
        conds.push(format!("upid = {upid}"));
    }
    if let Some(ts0) = req.ts_start {
        conds.push(format!("ts >= {ts0}"));
    }
    if let Some(ts1) = req.ts_end {
        conds.push(format!("ts <= {ts1}"));
    }
    let where_clause = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let sql = format!(
        "SELECT callstack_key, SUM(self_bytes), SUM(self_count)
         FROM callstack_sample
         {where_clause}
         GROUP BY callstack_key
         LIMIT 20000"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key: String = r.get(0)?;
        let bytes: i64 = r.get(1)?;
        let cnt: i64 = r.get(2)?;
        let frames: Vec<String> = key.split(';').map(|s| s.to_string()).collect();
        let val = if bytes > 0 { bytes as f64 } else { cnt as f64 };
        out.push((frames, val, val, cnt.max(0) as u64));
    }
    Ok(out)
}

/// Computes approximate retained heap size per root class from `heap_graph_object` / `heap_graph_reference`.
fn collect_heap_dominator_stacks(
    conn: &Connection,
    upid: Option<i64>,
) -> EngineResult<Vec<(Vec<String>, f64, f64, u64)>> {
    let filter_upid = match upid {
        Some(u) => u,
        None => {
            let first: Result<i64, _> = conn.query_row(
                "SELECT upid FROM heap_graph_object LIMIT 1",
                [],
                |r| r.get(0),
            );
            match first {
                Ok(u) => u,
                Err(_) => return Ok(Vec::new()),
            }
        }
    };

    let mut objs: AHashMap<i64, (String, i64, Option<String>)> = AHashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT graph_object_id, class_name, self_size, root_type
             FROM heap_graph_object WHERE upid = ?1 LIMIT 100000",
        )?;
        let mut rows = stmt.query(params![filter_upid])?;
        while let Some(r) = rows.next()? {
            objs.insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?));
        }
    }

    let mut adj: AHashMap<i64, Vec<(i64, String)>> = AHashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT owner_object_id, owned_object_id, field_name
             FROM heap_graph_reference WHERE upid = ?1 LIMIT 200000",
        )?;
        let mut rows = stmt.query(params![filter_upid])?;
        while let Some(r) = rows.next()? {
            let owner: i64 = r.get(0)?;
            let owned: i64 = r.get(1)?;
            let fname: String = r.get(2)?;
            adj.entry(owner).or_default().push((owned, fname));
        }
    }

    let mut class_retained: AHashMap<(String, String), (i64, u64)> = AHashMap::new();
    let mut visited: AHashSet<i64> = AHashSet::new();
    for (&oid, (cname, self_sz, root_type)) in &objs {
        if let Some(ref rt) = root_type {
            // Bounded BFS for retained bytes per root.
            let mut stack = vec![oid];
            let mut retained = 0i64;
            let mut count = 0u64;
            while let Some(cur) = stack.pop() {
                if !visited.insert(cur) || count >= 2048 {
                    continue;
                }
                if let Some((_, sz, _)) = objs.get(&cur) {
                    retained = retained.saturating_add((*sz).max(0));
                    count += 1;
                }
                if let Some(neighbors) = adj.get(&cur) {
                    for &(next, _) in neighbors {
                        if !visited.contains(&next) {
                            stack.push(next);
                        }
                    }
                }
            }
            let total = retained.max(*self_sz).max(0);
            let entry = class_retained
                .entry((rt.clone(), cname.clone()))
                .or_insert((0, 0));
            entry.0 = entry.0.saturating_add(total);
            entry.1 = entry.1.saturating_add(count.max(1));
        }
    }

    let mut stacks = Vec::new();
    for ((rt, cname), (bytes, cnt)) in class_retained {
        if bytes > 0 {
            stacks.push((vec![rt, cname], bytes as f64, bytes as f64, cnt));
        }
    }
    Ok(stacks)
}
