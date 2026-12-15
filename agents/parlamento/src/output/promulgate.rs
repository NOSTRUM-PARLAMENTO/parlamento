use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::baml_client::types::{AdrProposal, DecisionOption, PresidentialDecree};
use crate::core::chambers::Track;
use crate::security::guard;

const ADR_MAX_LINES: usize = 80;

struct PlannedWrite {
    path: PathBuf,
    content: String,
    previous: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PromulgatedFile {
    pub kind: String,
    pub path: String,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromulgationReport {
    pub dry_run: bool,
    pub track: Track,
    pub adr_created: bool,
    pub files: Vec<PromulgatedFile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DecisionOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chosen_option: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
}

/// What the chambers and the human added beyond the decree itself.
#[derive(Debug, Default, Clone, Copy)]
pub struct Deliberation<'a> {
    pub dissent: &'a [String],
    pub chosen: Option<&'a DecisionOption>,
}

pub fn promulgate(
    project_root: &Path,
    decree: &PresidentialDecree,
    track: Track,
    date: &str,
    dry_run: bool,
    record: Deliberation,
) -> Result<PromulgationReport, String> {
    let metadata = fs::symlink_metadata(project_root).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("El proyecto destino debe ser un directorio, no un enlace.".into());
    }
    let docs_dir = project_root.join("docs");
    let mut files = Vec::new();
    let mut writes = Vec::new();
    let mut adr_ref: Option<String> = None;

    let plan_slug = sanitize_slug(&decree.plan_slug)?;
    let plans_dir = docs_dir.join("plans");
    let next_plan = next_sequence(&plans_dir, 3);
    let plan_filename = format!("{next_plan:03}-{plan_slug}.md");
    let plan_relative = format!("docs/plans/{plan_filename}");

    // Rule 1: ADR threshold — only create an ADR when Colosseum ran or the decision is irreversible.
    // Aligned with docs-init & docs-audit: # ADR-NNNN heading first, single-value Status,
    // Deciders, References, <= 80 lines, and automatic update of docs/adr/README.md.
    let should_create_adr = track == Track::PlenaryColosseum || decree.requires_adr;
    let use_graph_store = project_root.join(".parlamento").join("graph").is_dir()
        || project_root.join(".parlamento").join("manifest.toml").is_file();
    if should_create_adr {
        let Some(adr) = &decree.adr else {
            return Err("El Decreto requiere ADR pero no trae el bloque adr.".into());
        };
        let slug = sanitize_slug(&adr.slug)?;
        let adr_dir = docs_dir.join("adr");

        if use_graph_store {
            let mut graph = parlamento_graph::load_graph(project_root)
                .map_err(|e| format!("Error cargando grafo: {e}"))?;
            let next_num = next_graph_adr_sequence(&graph);
            let adr_id = format!("ADR-{next_num:04}");
            let content = render_adr(next_num, adr, track, date, &plan_filename, decree, record);
            let node_rel = format!(".parlamento/graph/nodes/decisions/adr-{next_num:04}.toml");
            check_safe_markdown(&content, &node_rel)?;
            let (decision_node, edges) =
                parlamento_graph::parse_adr_markdown(&format!("{next_num:04}-{slug}.md"), &content)
                    .map_err(|e| format!("Error convirtiendo decreto a nodo Decision: {e}"))?;
            // P22-01: link affected_paths from ADR and tasks to matching ModuleNode via Constrains edges.
            let mut affected: Vec<String> = adr.affected_paths.clone().unwrap_or_default();
            for task in &decree.accepted_tasks {
                if let Some(paths) = &task.affected_paths {
                    affected.extend(paths.iter().cloned());
                }
            }
            for module in graph.modules.values() {
                let matches_module = affected.iter().any(|raw| {
                    let norm = raw.replace('\\', "/");
                    module.paths.iter().any(|glob| {
                        let prefix = glob.trim_end_matches("/**").trim_end_matches('*');
                        !prefix.is_empty() && norm.starts_with(prefix)
                    })
                });
                if matches_module {
                    graph.edges.push(parlamento_graph::Edge {
                        from: adr_id.clone(),
                        to: module.id.clone(),
                        kind: parlamento_graph::EdgeKind::Constrains,
                    });
                }
            }
            graph.decisions.insert(adr_id, decision_node);
            graph.edges.extend(edges);
            graph.canonicalize();

            let index_content = parlamento_graph::render_human_index(&graph);
            let index_path = adr_dir.join("README.md");
            let index_mode = if index_path.is_file() {
                "update"
            } else {
                "create"
            };
            if !dry_run {
                let new_hash = parlamento_graph::save_graph(project_root, &graph)
                    .map_err(|e| format!("Error guardando grafo: {e}"))?;
                if let Ok(mut manifest) = parlamento_graph::load_manifest(project_root) {
                    manifest.graph_hash = new_hash;
                    parlamento_graph::save_manifest(project_root, &manifest)
                        .map_err(|e| format!("Error actualizando manifest: {e}"))?;
                }
            }
            writes.push(PlannedWrite {
                path: index_path,
                content: index_content,
                previous: None,
            });
            adr_ref = Some(node_rel.clone());
            files.push(PromulgatedFile {
                kind: "adr".into(),
                path: node_rel,
                mode: "create".into(),
            });
            files.push(PromulgatedFile {
                kind: "adr_index".into(),
                path: "docs/adr/README.md".into(),
                mode: index_mode.into(),
            });
        } else {
            let next_num = next_sequence(&adr_dir, 4);
            let filename = format!("{next_num:04}-{slug}.md");
            let relative = format!("docs/adr/{filename}");
            let content = render_adr(next_num, adr, track, date, &plan_filename, decree, record);
            check_safe_markdown(&content, &relative)?;
            let line_count = content.lines().count();
            if line_count > ADR_MAX_LINES {
                return Err(format!(
                    "docs-audit bloqueó {relative}: {line_count} líneas (límite {ADR_MAX_LINES})"
                ));
            }
            let (index_write, index_mode) =
                plan_adr_index(&adr_dir, next_num, &filename, &adr.title, date)?;
            writes.push(PlannedWrite {
                path: adr_dir.join(&filename),
                content,
                previous: None,
            });
            writes.push(index_write);
            adr_ref = Some(relative.clone());
            files.push(PromulgatedFile {
                kind: "adr".into(),
                path: relative,
                mode: "create".into(),
            });
            files.push(PromulgatedFile {
                kind: "adr_index".into(),
                path: "docs/adr/README.md".into(),
                mode: index_mode,
            });
        }
    }

    // Plan file: always generated under docs/plans/NNN-<slug>.md (cervantes compact format)
    let plan_content = render_plan(decree, track, date, adr_ref.as_deref(), record);
    check_safe_markdown(&plan_content, &plan_relative)?;
    writes.push(PlannedWrite {
        path: plans_dir.join(&plan_filename),
        content: plan_content,
        previous: None,
    });
    files.push(PromulgatedFile {
        kind: "plan".into(),
        path: plan_relative,
        mode: "create".into(),
    });

    if let Some(goals_update) = decree
        .goals_update
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        let (write, mode) = plan_incremental(
            docs_dir.join("00-goals.md"),
            "Project goals",
            goals_update,
            date,
            adr_ref.as_deref(),
        )?;
        writes.push(write);
        files.push(PromulgatedFile {
            kind: "goals".into(),
            path: "docs/00-goals.md".into(),
            mode,
        });
    }

    if let Some(roadmap_update) = decree
        .roadmap_update
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        let (write, mode) = plan_incremental(
            docs_dir.join("01-roadmap.md"),
            "Project roadmap",
            roadmap_update,
            date,
            adr_ref.as_deref(),
        )?;
        writes.push(write);
        files.push(PromulgatedFile {
            kind: "roadmap".into(),
            path: "docs/01-roadmap.md".into(),
            mode,
        });
    }

    if !dry_run {
        commit_writes(&writes)?;
    }

    Ok(PromulgationReport {
        dry_run,
        track,
        adr_created: adr_ref.is_some(),
        files,
        options: decree.options.clone().unwrap_or_default(),
        chosen_option: record.chosen.map(|option| option.id.clone()),
        receipt: None,
    })
}

fn render_adr(
    number: usize,
    adr: &AdrProposal,
    track: Track,
    date: &str,
    plan_filename: &str,
    decree: &PresidentialDecree,
    record: Deliberation,
) -> String {
    let positives = if adr.positive_consequences.is_empty() {
        "- Sin consecuencias positivas registradas.".to_string()
    } else {
        adr.positive_consequences
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let tradeoffs = if adr.tradeoffs.is_empty() {
        "- Sin trade-offs registrados.".to_string()
    } else {
        adr.tradeoffs
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let dissent_section = dissent_section(record.dissent);
    let menu = option_lines(decree, record.chosen);
    let menu = if menu.is_empty() { menu } else { format!("\n{menu}") };
    format!(
        "# ADR-{number:04}: {}\n\n**Date:** {date}\n**Status:** Aceptado\n**Deciders:** Parlamento (Presidencia)\n**Track:** `{}` | **Residual risk:** {}/25\n\n## Context\n\n{}\n\n## Debated options\n\n- **Tesis:** {}\n- **Antítesis:** {}{menu}\n\n## Decision\n\n{}\n\n## Consequences\n\n### Positive\n\n{positives}\n\n### Trade-offs\n\n{tradeoffs}\n\n{dissent_section}## References\n\n- Related plan: [../plans/{plan_filename}](../plans/{plan_filename})\n- Affected goals: `docs/00-goals.md`\n",
        adr.title,
        track.as_str(),
        adr.residual_risk_score,
        adr.context,
        adr.thesis,
        adr.antithesis,
        adr.decision,
    )
}

fn plan_adr_index(
    adr_dir: &Path,
    number: usize,
    filename: &str,
    title: &str,
    date: &str,
) -> Result<(PlannedWrite, String), String> {
    let index_path = adr_dir.join("README.md");
    let row = format!("| [{number:04}]({filename}) | {title} | Aceptado | {date} |\n");
    check_safe_markdown(&row, "docs/adr/README.md")?;

    if index_path.is_file() {
        let previous = fs::read_to_string(&index_path).map_err(|error| error.to_string())?;
        let mut content = previous.clone();
        if !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&row);
        Ok((
            PlannedWrite {
                path: index_path,
                content,
                previous: Some(previous),
            },
            "append".into(),
        ))
    } else {
        let content = format!(
            "# Architecture decision records\n\n| # | Decisión | Estado | Fecha |\n| --- | --- | --- | --- |\n{row}"
        );
        Ok((
            PlannedWrite {
                path: index_path,
                content,
                previous: None,
            },
            "create".into(),
        ))
    }
}

fn render_plan(
    decree: &PresidentialDecree,
    track: Track,
    date: &str,
    adr_ref: Option<&str>,
    record: Deliberation,
) -> String {
    let adr_line = adr_ref.unwrap_or("none");
    let tasks = if decree.accepted_tasks.is_empty() {
        "- Sin tareas aprobadas.".to_string()
    } else {
        decree
            .accepted_tasks
            .iter()
            .map(|task| {
                let deps = if task.dependencies.is_empty() {
                    "ninguna".to_string()
                } else {
                    task.dependencies.join(", ")
                };
                format!(
                    "- [ ] `{}` | {} | entregable: {} | deps: {} | reversible: {} | riesgo: {}/25",
                    task.task_id,
                    task.title,
                    task.deliverable,
                    deps,
                    if task.reversible { "sí" } else { "no" },
                    task.estimated_risk
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let amendments = if decree.applied_amendments.is_empty() {
        "- Ninguna.".to_string()
    } else {
        decree
            .applied_amendments
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let human_brief_section = if let Some(brief) = &decree.human_brief {
        let mut lines = vec![
            "## Human brief".to_string(),
            String::new(),
            brief.plain_summary.trim().to_string(),
        ];
        if !brief.top_tradeoffs.is_empty() {
            lines.push(String::new());
            lines.push("### Top trade-offs".to_string());
            lines.push(String::new());
            for item in &brief.top_tradeoffs {
                lines.push(format!("- {item}"));
            }
        }
        if let Some(contrast) = brief
            .ceiling_vs_floor
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            lines.push(String::new());
            lines.push(format!("**Techo vs. Piso:** {contrast}"));
        }
        lines.push(String::new());
        lines.push(format!("**Qué decides tú:** {}", brief.what_you_decide.trim()));
        if let Some(hint) = brief
            .next_level_hint
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            lines.push(format!("**Siguiente escalón:** {hint}"));
        }
        lines.push(String::new());
        lines.push(String::new());
        lines.join("\n")
    } else {
        String::new()
    };
    format!(
        "---\nstatus: approved\nowner_agent: president\ncreated_at: {date}\ntrack: {}\nadr_ref: {adr_line}\nresidual_risk: {}/25\n---\n\n# {}\n\n{human_brief_section}## Summary\n\n{}\n\n## Tasks\n\n{tasks}\n\n## Applied amendments\n\n{amendments}\n{}{}",
        track.as_str(),
        decree.residual_risk_score,
        decree.plan_title,
        decree.summary,
        match option_lines(decree, record.chosen) {
            menu if menu.is_empty() => menu,
            menu => format!("\n## Options\n\n{menu}\n"),
        },
        match dissent_section(record.dissent) {
            section if section.is_empty() => section,
            section => format!("\n{}\n", section.trim_end()),
        },
    )
}

fn option_lines(decree: &PresidentialDecree, chosen: Option<&DecisionOption>) -> String {
    decree
        .options
        .iter()
        .flatten()
        .map(|option| {
            let state = match chosen {
                Some(pick) if pick.id == option.id => "elegida",
                Some(_) => "descartada",
                None => "pendiente",
            };
            let star = if option.recommended { ", recomendada" } else { "" };
            format!("- **{}** ({state}{star}): {} Trade-off: {}", option.id, option.label, option.tradeoff)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn dissent_section(dissent: &[String]) -> String {
    if dissent.is_empty() {
        return String::new();
    }
    let items = dissent
        .iter()
        .map(|item| format!("- {item}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("## Dissent\n\n{items}\n\n")
}

fn plan_incremental(
    target: PathBuf,
    title: &str,
    update: &str,
    date: &str,
    adr_ref: Option<&str>,
) -> Result<(PlannedWrite, String), String> {
    let ref_note = adr_ref
        .map(|adr| format!(" (`{adr}`)"))
        .unwrap_or_default();
    let patch_block = format!("\n## Update {date}{ref_note}\n\n{update}\n");
    check_safe_markdown(&patch_block, &target.to_string_lossy())?;

    if target.is_file() {
        let previous = fs::read_to_string(&target).map_err(|error| error.to_string())?;
        let mut content = previous.clone();
        if !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&patch_block);
        Ok((
            PlannedWrite {
                path: target,
                content,
                previous: Some(previous),
            },
            "append".into(),
        ))
    } else {
        let content = format!("# {title}\n{patch_block}");
        Ok((
            PlannedWrite {
                path: target,
                content,
                previous: None,
            },
            "create".into(),
        ))
    }
}

fn commit_writes(writes: &[PlannedWrite]) -> Result<(), String> {
    let ordered = writes
        .iter()
        .filter(|item| item.previous.is_none())
        .chain(writes.iter().filter(|item| item.previous.is_some()));
    let mut applied: Vec<&PlannedWrite> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    for item in ordered {
        let write_result = (|| -> std::io::Result<()> {
            if let Some(parent) = item.path.parent() {
                let mut missing = Vec::new();
                let mut cursor = Some(parent);
                while let Some(dir) = cursor {
                    if dir.as_os_str().is_empty() || dir.exists() {
                        break;
                    }
                    missing.push(dir.to_path_buf());
                    cursor = dir.parent();
                }
                missing.reverse();
                created_dirs.extend(missing);
                fs::create_dir_all(parent)?;
            }
            fs::write(&item.path, &item.content)
        })();
        if let Err(error) = write_result {
            for done in applied.into_iter().rev() {
                if let Some(previous) = &done.previous {
                    let _ = fs::write(&done.path, previous);
                } else {
                    let _ = fs::remove_file(&done.path);
                }
            }
            for dir in created_dirs.into_iter().rev() {
                let _ = fs::remove_dir(&dir);
            }
            return Err(error.to_string());
        }
        applied.push(item);
    }
    Ok(())
}

fn check_safe_markdown(content: &str, path: &str) -> Result<(), String> {
    if guard::contains_secret_content(content) {
        return Err(format!(
            "Guardia bloqueó la promulgación de {path}: contiene patrón de secreto"
        ));
    }
    if guard::contains_personal(content) {
        return Err(format!(
            "Guardia bloqueó la promulgación de {path}: contiene correo o ruta personal"
        ));
    }
    Ok(())
}

fn sanitize_slug(raw: &str) -> Result<String, String> {
    let slug = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();
    let collapsed = slug
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if collapsed.is_empty() {
        return Err("Slug inválido para documento promulgado".into());
    }
    Ok(collapsed)
}

fn next_sequence(dir: &Path, digits: usize) -> usize {
    let mut max_id = 0usize;
    for scan_dir in [dir.to_path_buf(), dir.join("archive")] {
        let Ok(entries) = fs::read_dir(&scan_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let is_file = entry.file_type().map(|ft| ft.is_file()).unwrap_or(false);
            if !is_file {
                continue;
            }
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if let Some(parsed) = parse_sequence_id(&text, digits) {
                if parsed > max_id {
                    max_id = parsed;
                }
            }
        }
    }
    max_id + 1
}

fn parse_sequence_id(name: &str, digits: usize) -> Option<usize> {
    if !name.ends_with(".md") || starts_with_date(name) {
        return None;
    }
    let bytes = name.as_bytes();
    if bytes.len() <= digits || bytes[digits] != b'-' {
        return None;
    }
    if !bytes[..digits].iter().all(u8::is_ascii_digit) {
        return None;
    }
    name[..digits].parse::<usize>().ok()
}

fn starts_with_date(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 7 {
        return false;
    }
    let year_prefix = (bytes[0] == b'1' && bytes[1] == b'9')
        || (bytes[0] == b'2' && bytes[1] == b'0');
    let year_ok = year_prefix && bytes[2].is_ascii_digit() && bytes[3].is_ascii_digit();
    if !year_ok || bytes[4] != b'-' {
        return false;
    }
    if !bytes[5].is_ascii_digit() || !bytes[6].is_ascii_digit() {
        return false;
    }
    let month = (bytes[5] - b'0') * 10 + (bytes[6] - b'0');
    let month_ok = (1..=12).contains(&month);
    let boundary_ok = bytes.get(7).map_or(true, |b| !b.is_ascii_digit());
    month_ok && boundary_ok
}

fn next_graph_adr_sequence(graph: &parlamento_graph::Graph) -> usize {
    graph
        .decisions
        .keys()
        .filter_map(|id| id.strip_prefix("ADR-").and_then(|n| n.parse::<usize>().ok()))
        .max()
        .unwrap_or(0)
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "parlamento-seq-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn sequence_ignores_date_prefixes_and_wrong_digit_counts() {
        let plans = TempDir::new("plans-dates");
        fs::write(plans.path.join("007-x.md"), "").unwrap();
        fs::write(plans.path.join("010-y.md"), "").unwrap();
        fs::write(plans.path.join("2026-11-x.md"), "").unwrap();
        fs::write(plans.path.join("0099-x.md"), "").unwrap();
        fs::write(plans.path.join("99-x.md"), "").unwrap();
        assert_eq!(next_sequence(&plans.path, 3), 11);

        let adr = TempDir::new("adr-dates");
        fs::write(adr.path.join("0013-x.md"), "").unwrap();
        fs::write(adr.path.join("2026-11-x.md"), "").unwrap();
        fs::write(adr.path.join("1999-01-old.md"), "").unwrap();
        assert_eq!(next_sequence(&adr.path, 4), 14);
    }

    #[test]
    fn sequence_includes_archive_subdir() {
        let plans_lower = TempDir::new("archive-lower");
        fs::create_dir_all(plans_lower.path.join("archive")).unwrap();
        fs::write(plans_lower.path.join("archive/009-z.md"), "").unwrap();
        fs::write(plans_lower.path.join("010-y.md"), "").unwrap();
        assert_eq!(next_sequence(&plans_lower.path, 3), 11);

        let plans_higher = TempDir::new("archive-higher");
        fs::create_dir_all(plans_higher.path.join("archive")).unwrap();
        fs::write(plans_higher.path.join("archive/012-z.md"), "").unwrap();
        fs::write(plans_higher.path.join("010-y.md"), "").unwrap();
        assert_eq!(next_sequence(&plans_higher.path, 3), 13);
    }

    #[test]
    fn sequence_ignores_readme_dirs_non_md_and_handles_empty_or_missing() {
        let dir = TempDir::new("ignored");
        fs::write(dir.path.join("README.md"), "").unwrap();
        fs::create_dir_all(dir.path.join("099-carpeta.md")).unwrap();
        fs::write(dir.path.join("099-notas.txt"), "").unwrap();
        assert_eq!(next_sequence(&dir.path, 3), 1);

        let empty = TempDir::new("empty");
        assert_eq!(next_sequence(&empty.path, 3), 1);

        let missing = empty.path.join("does-not-exist");
        assert_eq!(next_sequence(&missing, 3), 1);
    }
}
