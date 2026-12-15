use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HARD_EXCLUDED_FILES: &[&str] = &[
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENTS.md",
    "MEMORY.md",
    "ARCHIVE.md",
    "logs.md",
    "quizas.md",
    "credentials.json",
    "id_rsa",
    "id_ed25519",
];

const HARD_EXCLUDED_PREFIXES: &[&str] = &[
    "docs/",
    ".runs/",
    "target/",
    "node_modules/",
    ".cursor/",
    ".parlamento/holdout/",
    ".parlamento/graph/",
    ".git/",
    "logs/",
];

#[derive(Debug, Clone, Deserialize)]
pub struct ExportManifest {
    pub repos: BTreeMap<String, RepoExportSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RepoExportSpec {
    pub version: String,
    #[serde(default)]
    pub workspace_members: Vec<String>,
    pub include: Vec<String>,
    #[serde(default)]
    pub include_baml_client: bool,
    #[serde(default)]
    pub overlay_dir: Option<String>,
    #[serde(default)]
    pub rewrite_deps: BTreeMap<String, DepRewrite>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DepRewrite {
    pub git: String,
    pub tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReport {
    pub repo: String,
    pub version: String,
    pub dry_run: bool,
    pub files_count: usize,
    pub tree_hash: String,
    pub guard_findings: usize,
    pub output_dir: String,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub repo_root: PathBuf,
    pub target_repo: String,
    pub out_dir: PathBuf,
    pub dry_run: bool,
    pub receipt_path: Option<PathBuf>,
    pub manifest_path: Option<PathBuf>,
}

pub fn load_manifest(path: &Path) -> Result<ExportManifest, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("No se pudo leer el manifiesto {}: {e}", path.display()))?;
    toml::from_str(&raw)
        .map_err(|e| format!("Manifiesto de exportación inválido en {}: {e}", path.display()))
}

pub fn is_hard_excluded(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");

    for prefix in HARD_EXCLUDED_PREFIXES {
        if trimmed.starts_with(prefix) || trimmed.contains(&format!("/{prefix}")) {
            return true;
        }
    }

    let file_name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if HARD_EXCLUDED_FILES
        .iter()
        .any(|blocked| file_name.eq_ignore_ascii_case(blocked))
    {
        return true;
    }

    let lower = file_name.to_ascii_lowercase();
    if (lower == ".env" || lower.starts_with(".env.")) && lower != ".env.example" {
        return true;
    }
    if lower.ends_with(".pem") || lower.ends_with(".key") || lower.ends_with(".p12") {
        return true;
    }
    if trimmed.contains("/.runs/") || trimmed.ends_with("/.runs") {
        return true;
    }

    false
}

fn matches_include(rel_path: &str, patterns: &[String]) -> bool {
    let norm = rel_path.replace('\\', "/");
    for pat in patterns {
        let p = pat.trim().replace('\\', "/");
        if let Some(prefix) = p.strip_suffix("/**") {
            if norm == prefix || norm.starts_with(&format!("{prefix}/")) {
                return true;
            }
        } else if norm == p {
            return true;
        }
    }
    false
}

fn collect_source_files(repo_root: &Path) -> Result<Vec<String>, String> {
    if repo_root.join(".git").exists() {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(["ls-files", "-z"])
            .output()
            .map_err(|e| format!("Error ejecutando git ls-files: {e}"))?;
        if !output.status.success() {
            return Err("git ls-files devolvió un error".into());
        }
        let mut files = Vec::new();
        for chunk in output.stdout.split(|b| *b == 0) {
            if chunk.is_empty() {
                continue;
            }
            if let Ok(path) = std::str::from_utf8(chunk) {
                files.push(path.replace('\\', "/"));
            }
        }
        files.sort();
        return Ok(files);
    }

    let mut files = Vec::new();
    walk_plain(repo_root, repo_root, &mut files)?;
    files.sort();
    Ok(files)
}

fn walk_plain(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            if rel == ".git" || rel == "target" || rel == "node_modules" {
                continue;
            }
            walk_plain(root, &path, out)?;
        } else if meta.is_file() {
            out.push(rel);
        }
    }
    Ok(())
}

fn safe_rel_path(rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("Ruta absoluta prohibida en exportación: {rel}"));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => return Err(format!("Ruta inválida en exportación: {rel}")),
        }
    }
    Ok(clean)
}

fn copy_file_checked(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| format!("Error copiando {} -> {}: {e}", src.display(), dst.display()))
}

fn rewrite_cargo_toml(
    path: &Path,
    rewrites: &BTreeMap<String, DepRewrite>,
) -> Result<(), String> {
    if rewrites.is_empty() {
        return Ok(());
    }
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("Error parseando {}: {e}", path.display()))?;

    let mut changed = false;
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let Some(table) = doc.get_mut(section).and_then(|v| v.as_table_like_mut()) else {
            continue;
        };
        for (dep_name, rewrite) in rewrites {
            if table.contains_key(dep_name) {
                let mut inline = toml_edit::InlineTable::new();
                inline.insert("git", toml_edit::Value::from(rewrite.git.as_str()));
                inline.insert("tag", toml_edit::Value::from(rewrite.tag.as_str()));
                table.insert(dep_name, toml_edit::value(inline));
                changed = true;
            }
        }
    }

    if changed {
        fs::write(path, doc.to_string()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn compute_tree_hash(root: &Path) -> Result<(usize, String), String> {
    let mut files = Vec::new();
    walk_plain(root, root, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in &files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        let bytes = fs::read(root.join(rel)).map_err(|e| e.to_string())?;
        hasher.update(&bytes);
        hasher.update([0xffu8]);
    }
    let digest = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    Ok((files.len(), digest))
}

pub fn run_export(opts: &ExportOptions) -> Result<ExportReport, String> {
    let manifest_path = opts
        .manifest_path
        .clone()
        .unwrap_or_else(|| opts.repo_root.join(".parlamento").join("export.toml"));
    let manifest = load_manifest(&manifest_path)?;
    let spec = manifest.repos.get(&opts.target_repo).ok_or_else(|| {
        format!(
            "Repositorio '{}' no definido en {}",
            opts.target_repo,
            manifest_path.display()
        )
    })?;

    if let Some(receipt) = &opts.receipt_path {
        let abs_out = opts.out_dir.canonicalize().unwrap_or_else(|_| opts.out_dir.clone());
        let abs_receipt = receipt.canonicalize().unwrap_or_else(|_| receipt.clone());
        if abs_receipt.starts_with(&abs_out) {
            return Err("El recibo de exportación no puede escribirse dentro del directorio exportado.".into());
        }
    }

    if opts.out_dir.exists() {
        fs::remove_dir_all(&opts.out_dir)
            .map_err(|e| format!("No se pudo limpiar {}: {e}", opts.out_dir.display()))?;
    }
    fs::create_dir_all(&opts.out_dir).map_err(|e| e.to_string())?;

    let all_files = collect_source_files(&opts.repo_root)?;
    let mut cargo_tomls = Vec::new();

    for rel in all_files {
        if !matches_include(&rel, &spec.include) {
            continue;
        }
        if is_hard_excluded(&rel) {
            continue;
        }
        let clean_rel = safe_rel_path(&rel)?;
        let src = opts.repo_root.join(&clean_rel);
        if !src.is_file() {
            continue;
        }
        let dst = opts.out_dir.join(&clean_rel);
        copy_file_checked(&src, &dst)?;
        if clean_rel.file_name().and_then(|n| n.to_str()) == Some("Cargo.toml") {
            cargo_tomls.push(dst);
        }
    }

    if spec.include_baml_client {
        let baml_dir = opts
            .repo_root
            .join("agents")
            .join("parlamento")
            .join("src")
            .join("baml_client");
        if !baml_dir.join("mod.rs").is_file() {
            return Err(
                "Falta agents/parlamento/src/baml_client/mod.rs. Compila o ejecuta `npm ci --prefix agents/parlamento && cargo check -p parlamento` antes de exportar."
                    .into(),
            );
        }
        let mut baml_files = Vec::new();
        walk_plain(&baml_dir, &baml_dir, &mut baml_files)?;
        for rel in baml_files {
            let full_rel = format!("agents/parlamento/src/baml_client/{rel}");
            if is_hard_excluded(&full_rel) {
                continue;
            }
            let src = baml_dir.join(&rel);
            let dst = opts.out_dir.join(&full_rel);
            copy_file_checked(&src, &dst)?;
        }
    }

    if !spec.workspace_members.is_empty() {
        let members_toml = spec
            .workspace_members
            .iter()
            .map(|m| format!("    \"{m}\","))
            .collect::<Vec<_>>()
            .join("\n");
        let root_cargo = format!(
            "[workspace]\nresolver = \"2\"\nmembers = [\n{members_toml}\n]\n"
        );
        fs::write(opts.out_dir.join("Cargo.toml"), root_cargo).map_err(|e| e.to_string())?;
    }

    if let Some(overlay) = &spec.overlay_dir {
        let overlay_root = opts.repo_root.join(overlay);
        if overlay_root.is_dir() {
            let mut overlay_files = Vec::new();
            walk_plain(&overlay_root, &overlay_root, &mut overlay_files)?;
            for rel in overlay_files {
                if is_hard_excluded(&rel) {
                    return Err(format!(
                        "Archivo prohibido detectado en overlay '{}': {rel}",
                        overlay
                    ));
                }
                let clean_rel = safe_rel_path(&rel)?;
                copy_file_checked(&overlay_root.join(&clean_rel), &opts.out_dir.join(&clean_rel))?;
            }
        }
    }

    for cargo_toml in &cargo_tomls {
        rewrite_cargo_toml(cargo_toml, &spec.rewrite_deps)?;
    }

    let findings = parlamento_guard::scan(&opts.out_dir, true)?;
    if !findings.is_empty() {
        let details = findings
            .iter()
            .take(10)
            .map(|f| format!("{:?}: {} ({})", f.kind, f.path, f.detail))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "E_GUARD_PUBLISH: exportación bloqueada con {} hallazgo(s): {details}",
            findings.len()
        ));
    }

    let (files_count, tree_hash) = compute_tree_hash(&opts.out_dir)?;

    let report = ExportReport {
        repo: opts.target_repo.clone(),
        version: spec.version.clone(),
        dry_run: opts.dry_run,
        files_count,
        tree_hash,
        guard_findings: 0,
        output_dir: opts.out_dir.to_string_lossy().into_owned(),
    };

    if let Some(receipt_path) = &opts.receipt_path {
        if let Some(parent) = receipt_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        fs::write(receipt_path, body).map_err(|e| e.to_string())?;
    }

    Ok(report)
}
