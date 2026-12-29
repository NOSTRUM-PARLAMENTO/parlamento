use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::baml_client::types::{AdrProposal, DecisionOption, PresidentialDecree};
use crate::core::chambers::Track;
use crate::security::guard;

const ADR_MAX_LINES: usize = 80;
const MAX_SLUG_LEN: usize = 128;

fn reject_symlinks_under(root: &Path, target: &Path) -> Result<(), String> {
    let rel = target
        .strip_prefix(root)
        .map_err(|_| format!("Ruta fuera del proyecto destino: {}", target.display()))?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(format!(
                                "Enlace simbólico prohibido dentro del proyecto: {}",
                                cur.display()
                            ));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e.to_string()),
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "Componente de ruta inválido en promulgación: {}",
                    target.display()
                ));
            }
        }
    }
    Ok(())
}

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
    /// Siguiente paso tras promulgar: Inquisitor elige el carril de publicación (`git_ship`).
    /// Parlamento no publica ni autoriza publicar; solo nombra la herramienta y los archivos.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publish_with: Option<PublishHint>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublishHint {
    pub server: &'static str,
    pub tool: &'static str,
    pub cli: String,
    pub repo: String,
    pub files: Vec<String>,
}

impl PublishHint {
    pub fn new(project_root: &Path, files: Vec<String>) -> Self {
        let repo = project_root.to_string_lossy().into_owned();
        PublishHint {
            server: "inquisitor",
            tool: "git_ship",
            cli: format!("inquisitor ship --repo {repo} {}", files.join(" ")).trim_end().to_string(),
            repo,
            files,
        }
    }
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
    reject_symlinks_under(project_root, &docs_dir)?;
    let mut files = Vec::with_capacity(5);
    let mut writes = Vec::with_capacity(5);
    let mut adr_ref: Option<String> = None;

    let plan_slug = sanitize_slug(&decree.plan_slug)?;
    let plans_dir = docs_dir.join("plans");
    reject_symlinks_under(project_root, &plans_dir)?;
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
        reject_symlinks_under(project_root, &adr_dir)?;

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
                plan_adr_index(project_root, &adr_dir, next_num, &filename, &adr.title, date)?;
            let adr_target = adr_dir.join(&filename);
            reject_symlinks_under(project_root, &adr_target)?;
            writes.push(PlannedWrite {
                path: adr_target,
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
    let plan_target = plans_dir.join(&plan_filename);
    reject_symlinks_under(project_root, &plan_target)?;
    writes.push(PlannedWrite {
        path: plan_target,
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
            project_root,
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
            project_root,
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

    let publish_with = (!dry_run)
        .then(|| PublishHint::new(project_root, files.iter().map(|f| f.path.clone()).collect()));
    Ok(PromulgationReport {
        dry_run,
        track,
        adr_created: adr_ref.is_some(),
        files,
        options: decree.options.clone().unwrap_or_default(),
        chosen_option: record.chosen.map(|option| option.id.clone()),
        receipt: None,
        publish_with,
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
    let est = 512
        + adr.title.len()
        + adr.context.len()
        + adr.thesis.len()
        + adr.antithesis.len()
        + adr.decision.len()
        + adr.positive_consequences.len() * 48
        + adr.tradeoffs.len() * 48
        + record.dissent.len() * 48;
    let mut out = String::with_capacity(est);

    let _ = write!(
        out,
        "# ADR-{number:04}: {}\n\n**Date:** {date}\n**Status:** Aceptado\n**Deciders:** Parlamento (Presidencia)\n**Track:** `{}` | **Residual risk:** {}/25\n\n## Context\n\n{}\n\n## Debated options\n\n- **Tesis:** {}\n- **Antítesis:** {}",
        adr.title,
        track.as_str(),
        adr.residual_risk_score,
        adr.context,
        adr.thesis,
        adr.antithesis,
    );
    write_option_lines(&mut out, decree, record.chosen, true);

    out.push_str("\n\n## Decision\n\n");
    out.push_str(&adr.decision);
    out.push_str("\n\n## Consequences\n\n### Positive\n\n");
    if adr.positive_consequences.is_empty() {
        out.push_str("- Sin consecuencias positivas registradas.");
    } else {
        for (idx, item) in adr.positive_consequences.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str("- ");
            out.push_str(item);
        }
    }

    out.push_str("\n\n### Trade-offs\n\n");
    if adr.tradeoffs.is_empty() {
        out.push_str("- Sin trade-offs registrados.");
    } else {
        for (idx, item) in adr.tradeoffs.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str("- ");
            out.push_str(item);
        }
    }

    out.push_str("\n\n");
    if !record.dissent.is_empty() {
        out.push_str("## Dissent\n\n");
        for (idx, item) in record.dissent.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str("- ");
            out.push_str(item);
        }
        out.push_str("\n\n");
    }

    let _ = write!(
        out,
        "## References\n\n- Related plan: [../plans/{plan_filename}](../plans/{plan_filename})\n- Affected goals: `docs/00-goals.md`\n"
    );
    out
}

fn plan_adr_index(
    project_root: &Path,
    adr_dir: &Path,
    number: usize,
    filename: &str,
    title: &str,
    date: &str,
) -> Result<(PlannedWrite, String), String> {
    let index_path = adr_dir.join("README.md");
    reject_symlinks_under(project_root, &index_path)?;
    let mut row = String::with_capacity(filename.len() + title.len() + date.len() + 32);
    let _ = writeln!(row, "| [{number:04}]({filename}) | {title} | Aceptado | {date} |");
    check_safe_markdown(&row, "docs/adr/README.md")?;

    if index_path.is_file() {
        let previous = fs::read_to_string(&index_path).map_err(|error| error.to_string())?;
        let mut content = String::with_capacity(previous.len() + 1 + row.len());
        content.push_str(&previous);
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
        const HEADER: &str = "# Architecture decision records\n\n| # | Decisión | Estado | Fecha |\n| --- | --- | --- | --- |\n";
        let mut content = String::with_capacity(HEADER.len() + row.len());
        content.push_str(HEADER);
        content.push_str(&row);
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
    let est = 512
        + decree.plan_title.len()
        + decree.summary.len()
        + decree.accepted_tasks.len() * 112
        + decree.applied_amendments.len() * 48
        + record.dissent.len() * 48;
    let mut out = String::with_capacity(est);

    let _ = write!(
        out,
        "---\nstatus: approved\nowner_agent: president\ncreated_at: {date}\ntrack: {}\nadr_ref: {adr_line}\nresidual_risk: {}/25\n---\n\n# {}\n\n",
        track.as_str(),
        decree.residual_risk_score,
        decree.plan_title,
    );

    if let Some(brief) = &decree.human_brief {
        out.push_str("## Human brief\n\n");
        out.push_str(brief.plain_summary.trim());
        if !brief.top_tradeoffs.is_empty() {
            out.push_str("\n\n### Top trade-offs\n\n");
            for (idx, item) in brief.top_tradeoffs.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                out.push_str("- ");
                out.push_str(item);
            }
        }
        if let Some(contrast) = brief
            .ceiling_vs_floor
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            out.push_str("\n\n**Techo vs. Piso:** ");
            out.push_str(contrast);
        }
        out.push_str("\n\n**Qué decides tú:** ");
        out.push_str(brief.what_you_decide.trim());
        if let Some(hint) = brief
            .next_level_hint
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            out.push_str("\n**Siguiente escalón:** ");
            out.push_str(hint);
        }
        out.push_str("\n\n");
    }

    out.push_str("## Summary\n\n");
    out.push_str(&decree.summary);
    out.push_str("\n\n## Tasks\n\n");
    if decree.accepted_tasks.is_empty() {
        out.push_str("- Sin tareas aprobadas.");
    } else {
        for (idx, task) in decree.accepted_tasks.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let _ = write!(
                out,
                "- [ ] `{}` | {} | entregable: {} | deps: ",
                task.task_id, task.title, task.deliverable
            );
            if task.dependencies.is_empty() {
                out.push_str("ninguna");
            } else {
                for (d_idx, dep) in task.dependencies.iter().enumerate() {
                    if d_idx > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(dep);
                }
            }
            let _ = write!(
                out,
                " | reversible: {} | riesgo: {}/25",
                if task.reversible { "sí" } else { "no" },
                task.estimated_risk
            );
        }
    }

    out.push_str("\n\n## Applied amendments\n\n");
    if decree.applied_amendments.is_empty() {
        out.push_str("- Ninguna.");
    } else {
        for (idx, item) in decree.applied_amendments.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str("- ");
            out.push_str(item);
        }
    }
    out.push('\n');

    if let Some(opts) = &decree.options {
        if !opts.is_empty() {
            out.push_str("\n## Options\n\n");
            write_option_lines(&mut out, decree, record.chosen, false);
            out.push('\n');
        }
    }

    if !record.dissent.is_empty() {
        out.push_str("\n## Dissent\n\n");
        for (idx, item) in record.dissent.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str("- ");
            out.push_str(item);
        }
        out.push('\n');
    }

    out
}

fn write_option_lines(
    out: &mut String,
    decree: &PresidentialDecree,
    chosen: Option<&DecisionOption>,
    leading_newline: bool,
) {
    let Some(opts) = &decree.options else {
        return;
    };
    if opts.is_empty() {
        return;
    }
    if leading_newline {
        out.push('\n');
    }
    for (idx, option) in opts.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let state = match chosen {
            Some(pick) if pick.id == option.id => "elegida",
            Some(_) => "descartada",
            None => "pendiente",
        };
        let star = if option.recommended == Some(true) {
            ", recomendada"
        } else {
            ""
        };
        let _ = write!(
            out,
            "- **{}** ({state}{star}): {} Trade-off: {}",
            option.id, option.label, option.tradeoff
        );
    }
}

fn plan_incremental(
    project_root: &Path,
    target: PathBuf,
    title: &str,
    update: &str,
    date: &str,
    adr_ref: Option<&str>,
) -> Result<(PlannedWrite, String), String> {
    reject_symlinks_under(project_root, &target)?;
    let mut patch_block =
        String::with_capacity(24 + date.len() + adr_ref.map_or(0, |a| a.len() + 5) + update.len());
    patch_block.push_str("\n## Update ");
    patch_block.push_str(date);
    if let Some(adr) = adr_ref {
        patch_block.push_str(" (`");
        patch_block.push_str(adr);
        patch_block.push_str("`)");
    }
    patch_block.push_str("\n\n");
    patch_block.push_str(update);
    patch_block.push('\n');
    check_safe_markdown(&patch_block, &target.to_string_lossy())?;

    if target.is_file() {
        let previous = fs::read_to_string(&target).map_err(|error| error.to_string())?;
        let mut content = String::with_capacity(previous.len() + 1 + patch_block.len());
        content.push_str(&previous);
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
        let mut content = String::with_capacity(title.len() + 3 + patch_block.len());
        content.push_str("# ");
        content.push_str(title);
        content.push('\n');
        content.push_str(&patch_block);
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
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len().min(MAX_SLUG_LEN));
    let mut pending_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                // El guion solo cabe si detrás cabe al menos un carácter: nunca termina en '-'.
                if out.len() + 2 > MAX_SLUG_LEN {
                    break;
                }
                out.push('-');
            }
            if out.len() >= MAX_SLUG_LEN {
                break;
            }
            out.push(ch.to_ascii_lowercase());
            pending_dash = false;
        } else if !out.is_empty() {
            pending_dash = true;
        }
    }
    if out.is_empty() {
        return Err("Slug inválido para documento promulgado".into());
    }
    Ok(out)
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

#[cfg(test)]
mod slug_tests {
    use super::{sanitize_slug, MAX_SLUG_LEN};

    /// Copia literal del `sanitize_slug` previo a la v2 (sin tope de longitud).
    fn original(raw: &str) -> Result<String, String> {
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

    #[test]
    fn truncation_never_leaves_a_trailing_dash() {
        for len in [126usize, 127, 128, 129] {
            let raw = format!("{} b c", "a".repeat(len));
            let got = sanitize_slug(&raw).unwrap();
            assert!(got.len() <= MAX_SLUG_LEN && !got.ends_with('-'), "{len}: {got}");
        }
    }

    #[test]
    fn matches_original_whenever_the_result_fits() {
        const P: &[&str] = &["a", "Z", "9", " ", "-", "--", "_", "/", "..", "ñ", "🦀", "\t", "x y"];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = (x % 60) as usize;
            let raw: String = (0..n).map(|i| P[((x >> (i % 50)) as usize + i) % P.len()]).collect();
            let want = original(&raw);
            let got = sanitize_slug(&raw);
            match &want {
                Ok(w) if w.len() <= MAX_SLUG_LEN => assert_eq!(&got, &want, "{raw:?}"),
                Ok(_) => assert!(got.as_ref().is_ok_and(|g| g.len() <= MAX_SLUG_LEN && !g.ends_with('-'))),
                Err(_) => assert!(got.is_err(), "{raw:?}"),
            }
        }
    }
}
