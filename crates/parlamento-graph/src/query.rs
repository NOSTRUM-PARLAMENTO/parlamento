use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::model::{EdgeKind, Graph, Scope};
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

pub fn query_context(graph: &Graph, query: &ContextQuery) -> Result<ContextResult, GraphError> {
    let max_bytes = query.max_bytes.unwrap_or(DEFAULT_CONTEXT_MAX_BYTES);

    if let Some(target_id) = query.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(decision) = graph.decisions.get(target_id) {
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
            let bytes = serde_json::to_vec(&item)
                .map_err(|e| GraphError::Parse(e.to_string()))?
                .len();
            if bytes > max_bytes {
                return Err(GraphError::InvalidManifest(format!(
                    "E_CONTEXT_BUDGET: nodo {target_id} ({bytes} B) supera max_bytes ({max_bytes} B)"
                )));
            }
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
        .map(|p| p.replace('\\', "/").trim_start_matches("./").to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let norm_topics: Vec<String> = query
        .topics
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    // Find modules matching queried paths
    let mut matched_modules: BTreeSet<String> = BTreeSet::new();
    for module in graph.modules.values() {
        let hit = norm_paths.iter().any(|qp| {
            module
                .paths
                .iter()
                .any(|mp| qp == mp || qp.starts_with(&format!("{mp}/")) || mp.starts_with(qp))
        });
        if hit {
            matched_modules.insert(module.id.clone());
        }
    }

    // Nodes linked via edges to matched modules
    let mut edge_linked: BTreeSet<String> = BTreeSet::new();
    for edge in &graph.edges {
        if matches!(
            edge.kind,
            EdgeKind::Constrains | EdgeKind::Implements | EdgeKind::DependsOn
        ) {
            if matched_modules.contains(&edge.to) {
                edge_linked.insert(edge.from.clone());
            }
            if matched_modules.contains(&edge.from) {
                edge_linked.insert(edge.to.clone());
            }
        }
    }

    // Priority: 0 = global, 1 = direct module edge, 2 = tag/topic match
    let mut candidates: Vec<(u8, ContextItem)> = Vec::new();

    for decision in graph.decisions.values() {
        if !query.include_inactive && !decision.is_active() {
            continue;
        }
        let reason = if decision.scope == Scope::Global {
            Some((0u8, "global"))
        } else if edge_linked.contains(&decision.id) {
            Some((1u8, "module_edge"))
        } else if matches_topics(&decision.tags, &norm_topics) {
            Some((2u8, "topic"))
        } else {
            None
        };
        if let Some((prio, label)) = reason {
            candidates.push((
                prio,
                ContextItem {
                    id: decision.id.clone(),
                    kind: "decision".into(),
                    title: decision.title.clone(),
                    status: decision.status.clone(),
                    scope: decision.scope,
                    match_reason: label.into(),
                    summary: decision.summary_line(),
                    tags: decision.tags.clone(),
                },
            ));
        }
    }

    for inv in graph.invariants.values() {
        let reason = if inv.scope == Scope::Global {
            Some((0u8, "global"))
        } else if edge_linked.contains(&inv.id) {
            Some((1u8, "module_edge"))
        } else if matches_topics(&inv.tags, &norm_topics) {
            Some((2u8, "topic"))
        } else {
            None
        };
        if let Some((prio, label)) = reason {
            candidates.push((
                prio,
                ContextItem {
                    id: inv.id.clone(),
                    kind: "invariant".into(),
                    title: inv.title.clone(),
                    status: inv.severity.clone(),
                    scope: inv.scope,
                    match_reason: label.into(),
                    summary: inv.description.clone(),
                    tags: inv.tags.clone(),
                },
            ));
        }
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
    let total_matched = candidates.len();

    let mut nodes = Vec::new();
    let mut omitted_ids = Vec::new();
    let mut bytes_used = 2usize; // "[]"

    for (prio, item) in candidates {
        let item_bytes = serde_json::to_vec(&item)
            .map_err(|e| GraphError::Parse(e.to_string()))?
            .len()
            + 1;
        if bytes_used + item_bytes > max_bytes {
            if prio == 0 {
                return Err(GraphError::InvalidManifest(format!(
                    "E_CONTEXT_BUDGET: decisiones globales superan max_bytes ({max_bytes} B) al incluir {}",
                    item.id
                )));
            }
            omitted_ids.push(item.id);
        } else {
            bytes_used += item_bytes;
            nodes.push(item);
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
