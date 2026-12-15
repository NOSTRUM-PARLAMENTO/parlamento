use std::fs;
use std::path::Path;

use crate::model::{Decision, Edge, EdgeKind, ExtraSection, Graph, Scope};
use crate::store::GraphError;

pub fn parse_adr_markdown(filename: &str, raw: &str) -> Result<(Decision, Vec<Edge>), GraphError> {
    let content = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = content.lines().collect();

    let mut id = String::new();
    let mut title = String::new();
    let mut date = String::new();
    let mut status = String::new();
    let mut deciders = String::new();
    let mut extra_metadata = Vec::new();

    let slug = filename
        .strip_suffix(".md")
        .unwrap_or(filename)
        .split_once('-')
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| filename.to_string());

    let mut idx = 0usize;
    let mut in_fence: Option<(char, usize)> = None;

    // Parse header and metadata before first `## `
    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if let Some(fence) = detect_fence(trimmed) {
            toggle_fence(&mut in_fence, fence);
        }
        if in_fence.is_none() && trimmed.starts_with("## ") {
            break;
        }
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }
        if id.is_empty() && trimmed.starts_with("# ") {
            let heading = trimmed.trim_start_matches("# ").trim();
            if let Some((adr_id, rest)) = heading.split_once(':') {
                id = adr_id.trim().to_string();
                title = rest.trim().to_string();
            } else {
                return Err(GraphError::Parse(format!(
                    "{filename}: encabezado '# ADR-NNNN: Título' inválido: {heading}"
                )));
            }
        } else if let Some(val) = strip_meta(trimmed, "**Date:**") {
            date = val;
        } else if let Some(val) = strip_meta(trimmed, "**Status:**") {
            status = val;
        } else if let Some(val) = strip_meta(trimmed, "**Deciders:**") {
            deciders = val;
        } else if trimmed.starts_with("**") && trimmed.contains(":**") {
            extra_metadata.push(trimmed.to_string());
        } else {
            return Err(GraphError::Parse(format!(
                "{filename}:{}: texto sin asignar antes de la primera sección: {trimmed}",
                idx + 1
            )));
        }
        idx += 1;
    }

    if id.is_empty() {
        return Err(GraphError::Parse(format!(
            "{filename}: falta encabezado '# ADR-NNNN: Título'"
        )));
    }

    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_body: Vec<&str> = Vec::new();
    in_fence = None;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if let Some(fence) = detect_fence(trimmed) {
            toggle_fence(&mut in_fence, fence);
            current_body.push(line);
        } else if in_fence.is_none() && trimmed.starts_with("## ") {
            if let Some(heading) = current_heading.take() {
                sections.push((heading, trim_section_body(&current_body)));
                current_body.clear();
            }
            current_heading = Some(trimmed.trim_start_matches("## ").trim().to_string());
        } else {
            current_body.push(line);
        }
        idx += 1;
    }

    if let Some(heading) = current_heading.take() {
        sections.push((heading, trim_section_body(&current_body)));
    } else if current_body.iter().any(|l| !l.trim().is_empty()) {
        return Err(GraphError::Parse(format!(
            "{filename}: texto sin sección asignada"
        )));
    }

    let mut context = String::new();
    let mut decision_text = String::new();
    let mut alternatives_considered = String::new();
    let mut consequences = String::new();
    let mut references = String::new();
    let mut extra_sections = Vec::new();
    let mut section_order = Vec::new();

    for (heading, body) in sections {
        section_order.push(heading.clone());
        match heading.as_str() {
            "Context" => context = body,
            "Decision" => decision_text = body,
            "Alternatives considered" => alternatives_considered = body,
            "Consequences" => consequences = body,
            "References" => references = body,
            _ => extra_sections.push(ExtraSection { heading, body }),
        }
    }

    let tags = infer_tags(&id, &slug, &title);
    let edges = extract_supersedes_edges(&id, &references);

    let node = Decision {
        id,
        slug,
        title,
        status,
        date,
        scope: Scope::Global,
        deciders,
        extra_metadata,
        context,
        decision: decision_text,
        alternatives_considered,
        consequences,
        references,
        extra_sections,
        section_order,
        tags,
    };

    Ok((node, edges))
}

pub fn render_decision(decision: &Decision) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}: {}\n\n", decision.id, decision.title));
    if !decision.date.is_empty() {
        out.push_str(&format!("**Date:** {}\n", decision.date));
    }
    if !decision.status.is_empty() {
        out.push_str(&format!("**Status:** {}\n", decision.status));
    }
    if !decision.deciders.is_empty() {
        out.push_str(&format!("**Deciders:** {}\n", decision.deciders));
    }
    for meta in &decision.extra_metadata {
        out.push_str(meta);
        out.push('\n');
    }

    let order: Vec<String> = if !decision.section_order.is_empty() {
        decision.section_order.clone()
    } else {
        let mut default_order = Vec::new();
        if !decision.context.is_empty() {
            default_order.push("Context".into());
        }
        for extra in &decision.extra_sections {
            default_order.push(extra.heading.clone());
        }
        if !decision.decision.is_empty() {
            default_order.push("Decision".into());
        }
        if !decision.alternatives_considered.is_empty() {
            default_order.push("Alternatives considered".into());
        }
        if !decision.consequences.is_empty() {
            default_order.push("Consequences".into());
        }
        if !decision.references.is_empty() {
            default_order.push("References".into());
        }
        default_order
    };

    for heading in order {
        let body = match heading.as_str() {
            "Context" => Some(decision.context.as_str()),
            "Decision" => Some(decision.decision.as_str()),
            "Alternatives considered" => Some(decision.alternatives_considered.as_str()),
            "Consequences" => Some(decision.consequences.as_str()),
            "References" => Some(decision.references.as_str()),
            other => decision
                .extra_sections
                .iter()
                .find(|s| s.heading == other)
                .map(|s| s.body.as_str()),
        };
        if let Some(body) = body {
            out.push_str(&format!("\n## {heading}\n"));
            if !body.is_empty() {
                out.push('\n');
                out.push_str(body);
                out.push('\n');
            }
        }
    }

    out
}

pub fn migrate_adrs(adr_dir: &Path, graph: &mut Graph) -> Result<usize, GraphError> {
    if !adr_dir.is_dir() {
        return Ok(0);
    }
    let mut entries: Vec<_> = fs::read_dir(adr_dir)
        .map_err(|e| GraphError::Io(e.to_string()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()) == Some("md")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.len() >= 5 && n.as_bytes()[..4].iter().all(|b| b.is_ascii_digit()))
                    .unwrap_or(false)
        })
        .collect();
    entries.sort();

    let mut count = 0usize;
    for path in entries {
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let raw = fs::read_to_string(&path).map_err(|e| GraphError::Io(e.to_string()))?;
        let (decision, edges) = parse_adr_markdown(filename, &raw)?;
        graph.decisions.insert(decision.id.clone(), decision);
        graph.edges.extend(edges);
        count += 1;
    }
    graph.canonicalize();
    Ok(count)
}

pub fn render_human_index(graph: &Graph) -> String {
    let mut out = String::new();
    out.push_str("# Architecture decision records\n\n");
    out.push_str("Vista humana mínima generada desde `.parlamento/graph/`. ");
    out.push_str("Los agentes consultan `parlamento_context` (MCP) y validan con `parlamento check` (0 tokens).\n\n");
    out.push_str("Para leer una decisión completa en terminal: `npm run parlamento -- adr render ADR-0014`.\n\n");
    out.push_str("| # | Decisión | Estado | Fecha | Alcance |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for decision in graph.decisions.values() {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | `{}` |\n",
            decision.id,
            decision.title.replace('|', "\\|"),
            decision.status,
            decision.date,
            decision.scope.as_str()
        ));
    }
    out
}

fn strip_meta(line: &str, prefix: &str) -> Option<String> {
    line.strip_prefix(prefix).map(|s| s.trim().to_string())
}

fn detect_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn toggle_fence(state: &mut Option<(char, usize)>, fence: (char, usize)) {
    match *state {
        None => *state = Some(fence),
        Some((ch, len)) if ch == fence.0 && fence.1 >= len => *state = None,
        _ => {}
    }
}

fn trim_section_body(lines: &[&str]) -> String {
    let mut start = 0usize;
    let mut end = lines.len();
    while start < end && lines[start].trim().is_empty() {
        start += 1;
    }
    while end > start && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    lines[start..end]
        .iter()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

fn infer_tags(id: &str, slug: &str, title: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let lower = format!("{id} {slug} {title}").to_ascii_lowercase();
    for kw in [
        "parlamento",
        "inquisitor",
        "darwin",
        "rust",
        "baml",
        "wasm",
        "mcp",
        "guard",
        "colosseum",
        "evals",
        "tokens",
        "deska",
        "artifacts",
        "graph",
    ] {
        if lower.contains(kw) {
            tags.push(kw.to_string());
        }
    }
    tags.sort();
    tags.dedup();
    tags
}

fn extract_supersedes_edges(current_id: &str, references: &str) -> Vec<Edge> {
    let mut edges = Vec::new();
    for line in references.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("superseded by") && !lower.contains("superado por") {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i + 8 <= bytes.len() {
            if &bytes[i..i + 4] == b"ADR-"
                && bytes[i + 4..i + 8].iter().all(|b| b.is_ascii_digit())
            {
                let target = String::from_utf8_lossy(&bytes[i..i + 8]).into_owned();
                if target != current_id {
                    edges.push(Edge {
                        from: target,
                        to: current_id.to_string(),
                        kind: EdgeKind::Supersedes,
                    });
                }
                i += 8;
            } else {
                i += 1;
            }
        }
    }
    edges
}
