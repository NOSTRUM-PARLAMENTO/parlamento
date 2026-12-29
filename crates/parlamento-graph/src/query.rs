use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::model::{Decision, EdgeKind, Graph, Invariant, Scope};
use crate::store::GraphError;

pub const DEFAULT_CONTEXT_MAX_BYTES: usize = 8_192;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ContextQuery {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub include_inactive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    pub scope: Scope,
    pub match_reason: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextResult {
    pub nodes: Vec<ContextItem>,
    pub truncated: bool,
    pub total_matched: usize,
    pub omitted_ids: Vec<String>,
    pub bytes_used: usize,
    pub max_bytes: usize,
}

enum CandRef<'a> {
    Decision(&'a Decision),
    Invariant(&'a Invariant),
}

impl<'a> CandRef<'a> {
    #[inline]
    fn id(&self) -> &'a str {
        match self {
            CandRef::Decision(d) => &d.id,
            CandRef::Invariant(i) => &i.id,
        }
    }
}

#[inline]
fn json_escaped_str_len(s: &str) -> usize {
    let mut len = 2;
    for &b in s.as_bytes() {
        len += match b {
            b'"' | b'\\' | 0x08 | 0x0C | b'\n' | b'\r' | b'\t' => 2,
            0x00..=0x1F => 6,
            _ => 1,
        };
    }
    len
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn context_item_json_len(
    id: &str,
    kind: &str,
    title: &str,
    status: &str,
    scope: Scope,
    match_reason: &str,
    summary: &str,
    summary_ellipsis: bool,
    tags: &[String],
) -> usize {
    // {"id":,"kind":,"title":,"status":,"scope":,"match_reason":,"summary":} = 70 bytes
    let mut n = 70;
    n += json_escaped_str_len(id);
    n += json_escaped_str_len(kind);
    n += json_escaped_str_len(title);
    n += json_escaped_str_len(status);
    n += json_escaped_str_len(scope.as_str());
    n += json_escaped_str_len(match_reason);
    n += json_escaped_str_len(summary) + if summary_ellipsis { 3 } else { 0 };
    if !tags.is_empty() {
        // ,"tags":[...]
        n += 10;
        for (i, t) in tags.iter().enumerate() {
            if i > 0 {
                n += 1;
            }
            n += json_escaped_str_len(t);
        }
    }
    n
}

#[inline]
fn path_matches(qp: &str, mp: &str) -> bool {
    qp == mp
        || (qp.len() > mp.len() && qp.starts_with(mp) && qp.as_bytes()[mp.len()] == b'/')
        || mp.starts_with(qp)
}

pub fn query_context(graph: &Graph, query: &ContextQuery) -> Result<ContextResult, GraphError> {
    let max_bytes = query.max_bytes.unwrap_or(DEFAULT_CONTEXT_MAX_BYTES);

    if let Some(target_id) = query.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(decision) = graph.decisions.get(target_id) {
            let bytes = context_item_json_len(
                &decision.id,
                "decision",
                &decision.title,
                &decision.status,
                decision.scope,
                "id",
                &decision.decision,
                false,
                &decision.tags,
            );
            if bytes > max_bytes {
                return Err(GraphError::InvalidManifest(format!(
                    "E_CONTEXT_BUDGET: nodo {target_id} ({bytes} B) supera max_bytes ({max_bytes} B)"
                )));
            }
            let item = ContextItem {
                id: decision.id.clone(),
                kind: "decision".into(),
                title: decision.title.clone(),
                status: decision.status.clone(),
                scope: decision.scope,
                match_reason: "id".into(),
                summary: decision.decision.clone(),
                tags: decision.tags.clone(),
            };
            return Ok(ContextResult {
                nodes: vec![item],
                truncated: false,
                total_matched: 1,
                omitted_ids: Vec::new(),
                bytes_used: bytes,
                max_bytes,
            });
        }
        return Ok(ContextResult {
            nodes: Vec::new(),
            truncated: false,
            total_matched: 0,
            omitted_ids: Vec::new(),
            bytes_used: 2,
            max_bytes,
        });
    }

    let norm_paths: Vec<String> = query
        .paths
        .iter()
        .map(|p| {
            if p.contains('\\') {
                p.replace('\\', "/").trim_start_matches("./").to_string()
            } else {
                p.trim_start_matches("./").to_string()
            }
        })
        .filter(|p| !p.is_empty())
        .collect();
    let norm_topics: Vec<String> = query
        .topics
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    // Find modules matching queried paths
    let mut matched_modules: HashSet<&str> = HashSet::new();
    if !norm_paths.is_empty() {
        for module in graph.modules.values() {
            let hit = norm_paths
                .iter()
                .any(|qp| module.paths.iter().any(|mp| path_matches(qp, mp)));
            if hit {
                matched_modules.insert(module.id.as_str());
            }
        }
    }

    // Nodes linked via edges to matched modules
    let mut edge_linked: HashSet<&str> = HashSet::new();
    if !matched_modules.is_empty() {
        for edge in &graph.edges {
            if matches!(
                edge.kind,
                EdgeKind::Constrains | EdgeKind::Implements | EdgeKind::DependsOn
            ) {
                if matched_modules.contains(edge.to.as_str()) {
                    edge_linked.insert(edge.from.as_str());
                }
                if matched_modules.contains(edge.from.as_str()) {
                    edge_linked.insert(edge.to.as_str());
                }
            }
        }
    }

    // Priority: 0 = global, 1 = direct module edge, 2 = tag/topic match
    // BTreeMap iteration yields IDs in sorted order, so bucketing avoids sorting candidates.
    let mut dec_buckets: [Vec<&Decision>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut inv_buckets: [Vec<&Invariant>; 3] = [Vec::new(), Vec::new(), Vec::new()];

    let has_edges = !edge_linked.is_empty();
    let has_topics = !norm_topics.is_empty();

    for decision in graph.decisions.values() {
        if !query.include_inactive && !decision.is_active() {
            continue;
        }
        let prio = if decision.scope == Scope::Global {
            0usize
        } else if has_edges && edge_linked.contains(decision.id.as_str()) {
            1usize
        } else if has_topics && matches_topics(&decision.tags, &norm_topics) {
            2usize
        } else {
            continue;
        };
        dec_buckets[prio].push(decision);
    }

    for inv in graph.invariants.values() {
        let prio = if inv.scope == Scope::Global {
            0usize
        } else if has_edges && edge_linked.contains(inv.id.as_str()) {
            1usize
        } else if has_topics && matches_topics(&inv.tags, &norm_topics) {
            2usize
        } else {
            continue;
        };
        inv_buckets[prio].push(inv);
    }

    let total_matched = dec_buckets.iter().map(Vec::len).sum::<usize>()
        + inv_buckets.iter().map(Vec::len).sum::<usize>();

    let mut nodes = Vec::new();
    let mut omitted_ids = Vec::new();
    let mut bytes_used = 2usize; // "[]"

    const LABELS: [&str; 3] = ["global", "module_edge", "topic"];

    let mut process = |prio: usize, cand: CandRef<'_>| -> Result<(), GraphError> {
        let reason = LABELS[prio];
        let item_bytes = match cand {
            CandRef::Decision(d) => {
                let (sum, ell) = d.summary_slice();
                context_item_json_len(
                    &d.id, "decision", &d.title, &d.status, d.scope, reason, sum, ell, &d.tags,
                ) + 1
            }
            CandRef::Invariant(inv) => {
                context_item_json_len(
                    &inv.id,
                    "invariant",
                    &inv.title,
                    &inv.severity,
                    inv.scope,
                    reason,
                    &inv.description,
                    false,
                    &inv.tags,
                ) + 1
            }
        };
        if bytes_used + item_bytes > max_bytes {
            if prio == 0 {
                return Err(GraphError::InvalidManifest(format!(
                    "E_CONTEXT_BUDGET: decisiones globales superan max_bytes ({max_bytes} B) al incluir {}",
                    cand.id()
                )));
            }
            omitted_ids.push(cand.id().to_owned());
        } else {
            bytes_used += item_bytes;
            let item = match cand {
                CandRef::Decision(d) => ContextItem {
                    id: d.id.clone(),
                    kind: "decision".into(),
                    title: d.title.clone(),
                    status: d.status.clone(),
                    scope: d.scope,
                    match_reason: reason.into(),
                    summary: d.summary_line(),
                    tags: d.tags.clone(),
                },
                CandRef::Invariant(inv) => ContextItem {
                    id: inv.id.clone(),
                    kind: "invariant".into(),
                    title: inv.title.clone(),
                    status: inv.severity.clone(),
                    scope: inv.scope,
                    match_reason: reason.into(),
                    summary: inv.description.clone(),
                    tags: inv.tags.clone(),
                },
            };
            nodes.push(item);
        }
        Ok(())
    };

    for prio in 0..3 {
        let db = &dec_buckets[prio];
        let ib = &inv_buckets[prio];
        let (mut i, mut j) = (0, 0);
        while i < db.len() && j < ib.len() {
            if db[i].id <= ib[j].id {
                process(prio, CandRef::Decision(db[i]))?;
                i += 1;
            } else {
                process(prio, CandRef::Invariant(ib[j]))?;
                j += 1;
            }
        }
        while i < db.len() {
            process(prio, CandRef::Decision(db[i]))?;
            i += 1;
        }
        while j < ib.len() {
            process(prio, CandRef::Invariant(ib[j]))?;
            j += 1;
        }
    }

    omitted_ids.sort();
    let truncated = !omitted_ids.is_empty();

    Ok(ContextResult {
        nodes,
        truncated,
        total_matched,
        omitted_ids,
        bytes_used,
        max_bytes,
    })
}

fn matches_topics(tags: &[String], topics: &[String]) -> bool {
    if topics.is_empty() {
        return false;
    }
    tags.iter()
        .any(|tag| topics.iter().any(|t| tag.eq_ignore_ascii_case(t)))
}
