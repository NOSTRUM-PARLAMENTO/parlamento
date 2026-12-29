use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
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

/// Cualquier segmento de la ruta que coincida (sin distinguir mayúsculas) excluye el archivo,
/// también si es el último: un archivo llamado `docs`, `logs` o `target` queda fuera a propósito
/// (cierre por exceso). El original solo miraba prefijos de directorio y se saltaba con `DOCS/`.
const HARD_EXCLUDED_SEGMENTS: &[&str] = &[
    "docs",
    ".runs",
    "target",
    "node_modules",
    ".cursor",
    ".git",
    "logs",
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

#[inline]
fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    // Bytes, not `str` slicing: a non-ASCII name like `ñpem` must not panic.
    let (s, suffix) = (s.as_bytes(), suffix.as_bytes());
    s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

#[inline]
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    let (s, prefix) = (s.as_bytes(), prefix.as_bytes());
    s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

pub fn is_hard_excluded(rel_path: &str) -> bool {
    let norm: Cow<'_, str> = if rel_path.as_bytes().contains(&b'\\') {
        Cow::Owned(rel_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(rel_path)
    };
    let mut trimmed = norm.as_ref();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    while let Some(rest) = trimmed
        .strip_suffix('/')
        .or_else(|| trimmed.strip_suffix("/."))
    {
        trimmed = rest;
    }

    let mut prev_seg = "";
    let mut last_seg = "";
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if HARD_EXCLUDED_SEGMENTS
            .iter()
            .any(|b| seg.eq_ignore_ascii_case(b))
        {
            return true;
        }
        if prev_seg.eq_ignore_ascii_case(".parlamento")
            && (seg.eq_ignore_ascii_case("holdout") || seg.eq_ignore_ascii_case("graph"))
        {
            return true;
        }
        prev_seg = seg;
        last_seg = seg;
    }

    if last_seg.is_empty() {
        return false;
    }
    if HARD_EXCLUDED_FILES
        .iter()
        .any(|blocked| last_seg.eq_ignore_ascii_case(blocked))
    {
        return true;
    }
    if (last_seg.eq_ignore_ascii_case(".env") || starts_with_ignore_ascii_case(last_seg, ".env."))
        && !last_seg.eq_ignore_ascii_case(".env.example")
    {
        return true;
    }
    if ends_with_ignore_ascii_case(last_seg, ".pem")
        || ends_with_ignore_ascii_case(last_seg, ".key")
        || ends_with_ignore_ascii_case(last_seg, ".p12")
    {
        return true;
    }
    false
}

fn matches_include(rel_path: &str, patterns: &[String]) -> bool {
    let norm: Cow<'_, str> = if rel_path.as_bytes().contains(&b'\\') {
        Cow::Owned(rel_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(rel_path)
    };
    let norm = norm.as_ref();
    for pat in patterns {
        let p_trimmed = pat.trim();
        let p: Cow<'_, str> = if p_trimmed.as_bytes().contains(&b'\\') {
            Cow::Owned(p_trimmed.replace('\\', "/"))
        } else {
            Cow::Borrowed(p_trimmed)
        };
        let p = p.as_ref();
        if let Some(prefix) = p.strip_suffix("/**") {
            if norm == prefix
                || (norm.len() > prefix.len()
                    && norm.starts_with(prefix)
                    && norm.as_bytes()[prefix.len()] == b'/')
            {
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
    if rel.as_bytes().contains(&0) {
        return Err(format!("Byte NUL prohibido en ruta de exportación: {rel}"));
    }
    let norm: Cow<'_, str> = if rel.as_bytes().contains(&b'\\') {
        Cow::Owned(rel.replace('\\', "/"))
    } else {
        Cow::Borrowed(rel)
    };
    let p = Path::new(norm.as_ref());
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
    if clean.as_os_str().is_empty() {
        return Err(format!("Ruta vacía prohibida en exportación: {rel}"));
    }
    Ok(clean)
}

fn resolve_nonexistent(path: &Path) -> Result<PathBuf, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    // El SO resuelve el prefijo existente de la ruta CRUDA: así `enlace/..` sigue al enlace igual
    // que lo hará `fs::write`. Un `..` léxico previo daba otra ruta distinta a la real.
    let comps: Vec<Component> = abs.components().collect();
    let mut split = comps.len();
    while split > 0 {
        let prefix: PathBuf = comps[..split].iter().collect();
        if fs::symlink_metadata(&prefix).is_ok() {
            let mut resolved = prefix
                .canonicalize()
                .map_err(|e| format!("No se pudo resolver {}: {e}", prefix.display()))?;
            for comp in &comps[split..] {
                match comp {
                    Component::Normal(seg) => resolved.push(seg),
                    Component::CurDir => {}
                    _ => {
                        return Err(format!(
                            "Ruta con `..` en un tramo inexistente: {}",
                            path.display()
                        ))
                    }
                }
            }
            return Ok(resolved);
        }
        split -= 1;
    }
    Err(format!("Ruta sin prefijo existente: {}", path.display()))
}

fn reject_symlinks_under(root: &Path, target: &Path) -> Result<(), String> {
    let rel = target
        .strip_prefix(root)
        .map_err(|_| format!("Ruta fuera del repositorio origen: {}", target.display()))?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(format!(
                        "Enlace simbólico prohibido en exportación: {}",
                        cur.display()
                    ));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    Ok(())
}

fn copy_file_checked(
    src: &Path,
    dst: &Path,
    created_dirs: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("Error leyendo metadata de {}: {e}", src.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "Enlace simbólico o archivo inválido bloqueado en exportación: {}",
            src.display()
        ));
    }
    if let Some(parent) = dst.parent() {
        if !created_dirs.contains(parent) {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            created_dirs.insert(parent.to_path_buf());
        }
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
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut files = Vec::new();
    walk_plain(root, root, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut path_buf = root.to_path_buf();
    for rel in &files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        path_buf.clear();
        path_buf.push(root);
        path_buf.push(rel);
        let mut f = File::open(&path_buf).map_err(|e| e.to_string())?;
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        hasher.update([0xffu8]);
    }
    let digest_bytes = hasher.finalize();
    let mut digest = String::with_capacity(64);
    for &b in &digest_bytes {
        digest.push(HEX[(b >> 4) as usize] as char);
        digest.push(HEX[(b & 0x0f) as usize] as char);
    }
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
        let abs_out = resolve_nonexistent(&opts.out_dir)?;
        let abs_receipt = resolve_nonexistent(receipt)?;
        if abs_receipt.starts_with(&abs_out) {
            return Err("El recibo de exportación no puede escribirse dentro del directorio exportado.".into());
        }
    }

    if opts.out_dir.exists() {
        let meta = fs::symlink_metadata(&opts.out_dir).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err("El directorio de salida no puede ser un enlace simbólico.".into());
        }
        fs::remove_dir_all(&opts.out_dir)
            .map_err(|e| format!("No se pudo limpiar {}: {e}", opts.out_dir.display()))?;
    }
    fs::create_dir_all(&opts.out_dir).map_err(|e| e.to_string())?;

    let all_files = collect_source_files(&opts.repo_root)?;
    let mut cargo_tomls = Vec::new();
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    created_dirs.insert(opts.out_dir.clone());

    for rel in all_files {
        if !matches_include(&rel, &spec.include) {
            continue;
        }
        if is_hard_excluded(&rel) {
            continue;
        }
        let clean_rel = safe_rel_path(&rel)?;
        let src = opts.repo_root.join(&clean_rel);
        let Ok(meta) = fs::symlink_metadata(&src) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let dst = opts.out_dir.join(&clean_rel);
        copy_file_checked(&src, &dst, &mut created_dirs)?;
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
        reject_symlinks_under(&opts.repo_root, &baml_dir)?;
        let mut baml_files = Vec::new();
        walk_plain(&baml_dir, &baml_dir, &mut baml_files)?;
        for rel in baml_files {
            let full_rel = format!("agents/parlamento/src/baml_client/{rel}");
            if is_hard_excluded(&full_rel) {
                continue;
            }
            let clean_rel = safe_rel_path(&rel)?;
            let src = baml_dir.join(&clean_rel);
            let dst = opts.out_dir.join("agents/parlamento/src/baml_client").join(&clean_rel);
            copy_file_checked(&src, &dst, &mut created_dirs)?;
        }
    }

    if !spec.workspace_members.is_empty() {
        let mut root_cargo = String::with_capacity(64 + spec.workspace_members.len() * 32);
        root_cargo.push_str("[workspace]\nresolver = \"2\"\nmembers = [\n");
        for m in &spec.workspace_members {
            let _ = safe_rel_path(m)?;
            root_cargo.push_str("    \"");
            root_cargo.push_str(m);
            root_cargo.push_str("\",\n");
        }
        root_cargo.push_str("]\n");
        fs::write(opts.out_dir.join("Cargo.toml"), root_cargo).map_err(|e| e.to_string())?;
    }

    if let Some(overlay) = &spec.overlay_dir {
        let safe_overlay = safe_rel_path(overlay)?;
        let overlay_root = opts.repo_root.join(&safe_overlay);
        reject_symlinks_under(&opts.repo_root, &overlay_root)?;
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
                copy_file_checked(
                    &overlay_root.join(&clean_rel),
                    &opts.out_dir.join(&clean_rel),
                    &mut created_dirs,
                )?;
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
        if fs::symlink_metadata(receipt_path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err("El recibo de exportación no puede ser un enlace simbólico.".into());
        }
        let body = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        fs::write(receipt_path, body).map_err(|e| e.to_string())?;
    }

    Ok(report)
}

#[cfg(all(test, unix))]
mod confinement_tests {
    use super::resolve_nonexistent;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("export-conf-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn parent_after_symlink_follows_the_os_not_the_lexical_path() {
        let root = tmp("dotdot");
        fs::create_dir_all(root.join("out")).unwrap();
        fs::create_dir_all(root.join("elsewhere/deep")).unwrap();
        symlink(root.join("elsewhere/deep"), root.join("out/link")).unwrap();
        let got = resolve_nonexistent(&root.join("out/link/../receipt.json")).unwrap();
        // El SO resuelve `out/link/..` como `elsewhere`, no como `out`.
        assert_eq!(got, root.join("elsewhere/receipt.json"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dangling_symlink_and_parent_in_missing_tail_are_rejected() {
        let root = tmp("dangling");
        symlink(root.join("missing"), root.join("dangling")).unwrap();
        assert!(resolve_nonexistent(&root.join("dangling/receipt.json")).is_err());
        assert!(resolve_nonexistent(&root.join("nope/../receipt.json")).is_err());
        assert_eq!(
            resolve_nonexistent(&root.join("new/./receipt.json")).unwrap(),
            root.join("new/receipt.json")
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
