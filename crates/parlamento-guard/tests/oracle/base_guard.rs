// Copia literal de crates/parlamento-guard/src/lib.rs previa a la optimización v2 (laboratorio xlang).
// Es el oráculo de equivalencia del guard: no editar salvo para seguir a la versión aprobada.
#![allow(dead_code)]
#[allow(unused_imports)]
pub use parlamento_guard::git; // idéntico en ambas versiones

use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};
use std::process::Command;
use std::sync::OnceLock;

use ignore::WalkBuilder;
use regex::bytes::RegexSet;
use serde::{Deserialize, Serialize};

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".runs",
    "dist",
    ".fallow",
    "__pycache__",
];
const CONTEXT_FILES: &[&str] = &[
    "CLAUDE.md",
    "CLAUDE.local.md",
    "AGENTS.md",
    "MEMORY.md",
    "ARCHIVE.md",
    "logs.md",
];
const BLOCK: usize = 262_144;
const OVERLAP: usize = 4_096;

const SECRET_MARKERS: &[(&str, &str)] = &[
    ("AKIA", "access key de AWS"),
    ("ghp_", "token de GitHub"),
    ("github_pat_", "token de GitHub"),
    ("sk-ant-", "clave de Anthropic"),
    ("sk-proj-", "clave de OpenAI"),
];

/// Bounded repetitions so every match fits in `OVERLAP`.
const SECRET_PATTERNS: &[(&str, &str)] = &[
    (
        r"-----BEGIN (?:RSA |EC |OPENSSH |DSA |PGP |ENCRYPTED )?PRIVATE KEY-----",
        "clave privada",
    ),
    (r"(?-u:\b)ASIA[0-9A-Z]{16}(?-u:\b)", "access key de AWS"),
    (r"(?-u:\b)gh[ousr]_[A-Za-z0-9]{36}", "token de GitHub"),
    (r"(?-u:\b)sk-[A-Za-z0-9_-]{32}", "clave de OpenAI"),
    (r"(?-u:\b)AIza[0-9A-Za-z_-]{35}(?-u:\b)", "clave de Google"),
    (r"(?-u:\b)xox[abprs]-[A-Za-z0-9-]{10}", "token de Slack"),
    (r"(?-u:\b)[rs]k_live_[A-Za-z0-9]{20}", "clave de Stripe"),
    (
        r#"(?i-u:\b(?:api[_-]?key|secret|token|password|passwd|contraseña)\b["']?\s*[:=]\s*["'][^"'\s]{12}(?:[^"'\s]{0,500}["']|[^"'\s]{501}))"#,
        "credencial asignada en el código",
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FindingKind {
    Secret,
    Personal,
    Context,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub kind: FindingKind,
    pub path: String,
    pub detail: String,
}

pub fn scan(root: &Path, publish: bool) -> Result<Vec<Finding>, String> {
    let metadata = std::fs::symlink_metadata(root).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("El guardia solo escanea un directorio, no un enlace.".into());
    }
    let mut findings = Vec::new();
    if let Some(git_files) = git_unignored_files(root) {
        scan_git_files(root, &git_files, publish, &mut findings)?;
    } else {
        walk(root, publish, &mut findings)?;
    }
    findings.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(kind_order(left.kind).cmp(&kind_order(right.kind)))
            .then(left.detail.cmp(&right.detail))
    });
    findings.dedup();
    Ok(findings)
}

/// Scans text already in memory, such as a session task or artifact.
pub fn scan_text(label: &str, text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    if contains_secret_content(text) {
        findings.push(Finding {
            kind: FindingKind::Secret,
            path: label.to_string(),
            detail: "patrón de credencial o llave en contenido".into(),
        });
    }
    if contains_personal(text) {
        findings.push(Finding {
            kind: FindingKind::Personal,
            path: label.to_string(),
            detail: "correo o ruta de usuario".into(),
        });
    }
    findings
}

/// Private unversioned anonymization dictionary (`Plan 028` S3-LOCAL / `Plan 036` W1-04).
/// Must always live outside any Git worktree; replaces private entities, domains, and acronyms
/// with neutral aliases (`PROJ_A`, `MOD_B`) and verifies 0 remaining matches.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrivateDictionary {
    /// Pairs of `(private_term, neutral_alias)`.
    pub entries: Vec<(String, String)>,
}

impl PrivateDictionary {
    /// Loads a `term=alias` dictionary strictly outside any Git worktree (0 extra dependencies).
    pub fn load_outside_git(path: &Path) -> Result<Self, String> {
        if is_inside_git_worktree(path) {
            return Err("El diccionario privado no puede vivir dentro de un worktree Git.".into());
        }
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut pairs = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((term, alias)) = trimmed.split_once('=') {
                pairs.push((term.trim().to_string(), alias.trim().to_string()));
            }
        }
        Ok(Self::from_pairs(pairs))
    }

    pub fn from_pairs(pairs: Vec<(String, String)>) -> Self {
        let mut entries: Vec<(String, String)> = pairs
            .into_iter()
            .filter(|(t, a)| !t.trim().is_empty() && !a.trim().is_empty())
            .collect();
        entries.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        Self { entries }
    }

    /// Case-insensitive replacement of every private term with its neutral alias.
    pub fn anonymize(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (term, alias) in &self.entries {
            out = replace_case_insensitive(&out, term, alias);
        }
        out
    }

    /// Returns any private term still present in `text` (case-insensitive). Empty means 0 leaks.
    pub fn scan_leaks(&self, text: &str) -> Vec<String> {
        let lower = text.to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|(term, _)| lower.contains(&term.to_ascii_lowercase()))
            .map(|(term, _)| term.clone())
            .collect()
    }
}

/// Returns `true` if `path` (or any existing ancestor) lies inside a Git worktree.
pub fn is_inside_git_worktree(path: &Path) -> bool {
    let mut current = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            return true;
        }
        current = dir.parent();
    }
    false
}

/// Checks whether `text` leaks a repository basename or domain-specific path segment (`Plan 034` L-02).
pub fn contains_repo_identity(text: &str, repo_basename: &str) -> bool {
    let trimmed = repo_basename.trim();
    if trimmed.len() < 3 {
        return false;
    }
    text.to_ascii_lowercase()
        .contains(&trimmed.to_ascii_lowercase())
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let needle_lc = needle.to_ascii_lowercase();
    if needle_lc.is_empty() {
        return haystack.to_string();
    }
    let hay_lc = haystack.to_ascii_lowercase();
    if hay_lc.len() != haystack.len() {
        return haystack.replace(needle, replacement);
    }
    let mut out = String::with_capacity(haystack.len());
    let mut pos = 0;
    while let Some(rel) = hay_lc[pos..].find(&needle_lc) {
        let idx = pos + rel;
        out.push_str(&haystack[pos..idx]);
        out.push_str(replacement);
        pos = idx + needle_lc.len();
    }
    out.push_str(&haystack[pos..]);
    out
}

fn git_unignored_files(root: &Path) -> Option<Vec<String>> {
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let files = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).replace('\\', "/"))
        .collect();
    Some(files)
}

fn scan_git_files(
    root: &Path,
    files: &[String],
    publish: bool,
    findings: &mut Vec<Finding>,
) -> Result<(), String> {
    let mut docs_flagged = false;
    for relative in files {
        let mut parts = relative.split('/');
        if parts
            .clone()
            .any(|segment| SKIP_DIRS.iter().any(|skip| *skip == segment))
        {
            continue;
        }
        let path = root.join(relative);
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        let relative = relative_path(root, &path)?;
        let name_text = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if is_secret_name(&name_text) {
            findings.push(Finding {
                kind: FindingKind::Secret,
                path: relative.clone(),
                detail: "archivo sensible por nombre".into(),
            });
        }
        if publish && is_context_file(&name_text) {
            findings.push(Finding {
                kind: FindingKind::Context,
                path: relative.clone(),
                detail: "archivo de contexto interno".into(),
            });
        }
        if publish
            && !docs_flagged
            && parts
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case("docs"))
        {
            docs_flagged = true;
            findings.push(Finding {
                kind: FindingKind::Context,
                path: "docs".into(),
                detail: "carpeta de documentación interna".into(),
            });
        }
        scan_file_content(&path, &relative, findings)?;
    }
    Ok(())
}

/// Without `.git`, `.gitignore` still applies: a folder outside Git keeps data and tools there.
fn walk(root: &Path, publish: bool, findings: &mut Vec<Finding>) -> Result<(), String> {
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| {
            !(entry.file_type().is_some_and(|kind| kind.is_dir())
                && SKIP_DIRS
                    .iter()
                    .any(|skip| *skip == entry.file_name().to_string_lossy()))
        })
        .build();
    for entry in walker {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.depth() == 0 {
            continue;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if entry.path_is_symlink() {
            continue;
        }
        let name_text = entry.file_name().to_string_lossy();
        let path = entry.path();
        let relative = relative_path(root, path)?;
        if is_secret_name(&name_text) {
            findings.push(Finding {
                kind: FindingKind::Secret,
                path: relative.clone(),
                detail: "archivo sensible por nombre".into(),
            });
        }
        if publish && is_context_file(&name_text) {
            findings.push(Finding {
                kind: FindingKind::Context,
                path: relative.clone(),
                detail: "archivo de contexto interno".into(),
            });
        }
        if file_type.is_dir() {
            if publish && name_text.eq_ignore_ascii_case("docs") {
                findings.push(Finding {
                    kind: FindingKind::Context,
                    path: relative,
                    detail: "carpeta de documentación interna".into(),
                });
            }
        } else if file_type.is_file() {
            scan_file_content(path, &relative, findings)?;
        }
    }
    Ok(())
}

fn scan_file_content(
    path: &Path,
    relative: &str,
    findings: &mut Vec<Finding>,
) -> Result<(), String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut found = Vec::new();
    for_each_window(file, |text| {
        for finding in scan_text(relative, text) {
            if !found.contains(&finding) {
                found.push(finding);
            }
        }
        found.len() < 2
    })?;
    findings.append(&mut found);
    Ok(())
}

#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16(fn([u8; 2]) -> u16),
}

/// Windows end at whitespace when possible, so a block edge does not split a token.
fn for_each_window(
    mut reader: impl Read,
    mut visit: impl FnMut(&str) -> bool,
) -> Result<(), String> {
    let mut pending = Vec::new();
    let mut encoding = None;
    loop {
        let mut raw = Vec::new();
        reader
            .by_ref()
            .take(BLOCK as u64)
            .read_to_end(&mut raw)
            .map_err(|error| error.to_string())?;
        let last = raw.len() < BLOCK;
        let kind = match encoding {
            Some(kind) => kind,
            None => {
                let kind = match raw.get(..2) {
                    Some([0xFF, 0xFE]) => Encoding::Utf16(u16::from_le_bytes),
                    Some([0xFE, 0xFF]) => Encoding::Utf16(u16::from_be_bytes),
                    _ if raw.contains(&0) => return Ok(()),
                    _ => Encoding::Utf8,
                };
                *encoding.insert(kind)
            }
        };
        match kind {
            Encoding::Utf8 => pending.append(&mut raw),
            Encoding::Utf16(decode) => {
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|pair| decode([pair[0], pair[1]]))
                    .collect();
                pending.extend(String::from_utf16_lossy(&units).into_bytes());
            }
        }
        let end = if last {
            pending.len()
        } else {
            whitespace_before(&pending, pending.len())
        };
        if !visit(&String::from_utf8_lossy(&pending[..end])) || last {
            return Ok(());
        }
        let start = whitespace_before(&pending, end.saturating_sub(OVERLAP));
        pending.drain(..start);
    }
}

fn whitespace_before(bytes: &[u8], limit: usize) -> usize {
    let floor = limit.saturating_sub(OVERLAP);
    bytes[floor..limit]
        .iter()
        .rposition(u8::is_ascii_whitespace)
        .map_or(limit, |offset| floor + offset)
}

pub fn contains_secret_content(text: &str) -> bool {
    marker_kind(text).is_some() || secret_patterns().is_match(text.as_bytes())
}

pub fn secret_kind(text: &str) -> Option<&'static str> {
    if let Some(kind) = marker_kind(text) {
        return Some(kind);
    }
    secret_patterns()
        .matches(text.as_bytes())
        .into_iter()
        .next()
        .map(|index| SECRET_PATTERNS[index].1)
}

fn secret_patterns() -> &'static RegexSet {
    static PATTERNS: OnceLock<RegexSet> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        RegexSet::new(SECRET_PATTERNS.iter().map(|(pattern, _)| *pattern))
            .expect("patrones del guardia")
    })
}

fn marker_kind(text: &str) -> Option<&'static str> {
    SECRET_MARKERS.iter().find_map(|(marker, kind)| {
        let matched = text.match_indices(marker).any(|(index, _)| {
            let tail = text[index + marker.len()..].bytes();
            tail.take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                .take(12)
                .count()
                == 12
        });
        matched.then_some(*kind)
    })
}

pub fn contains_personal(text: &str) -> bool {
    contains_home_path(text) || contains_email(text)
}

fn contains_home_path(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains(concat!(":", "\\users\\"))
        || lower.contains(concat!("/", "users/"))
        || lower.contains(concat!("/", "home/"))
        || lower.contains(concat!("\\", "home\\"))
}

fn contains_email(text: &str) -> bool {
    if !text.as_bytes().contains(&b'@') {
        return false;
    }
    let chars: Vec<char> = text.chars().collect();
    for (index, character) in chars.iter().enumerate() {
        if *character != '@' || index == 0 {
            continue;
        }
        let mut start = index;
        while start > 0 && is_local(chars[start - 1]) {
            start -= 1;
        }
        if start == index {
            continue;
        }
        let mut end = index + 1;
        while end < chars.len() && is_domain(chars[end]) {
            end += 1;
        }
        if end == index + 1 {
            continue;
        }
        let domain: String = chars[index + 1..end].iter().collect();
        let address: String = chars[start..end].iter().collect();
        let Some(tld) = domain.rsplit('.').next() else {
            continue;
        };
        if !domain.contains('.')
            || tld.len() < 2
            || !tld.chars().all(|item| item.is_ascii_alphabetic())
        {
            continue;
        }
        if CONTEXT_FILES.contains(&domain.as_str()) {
            continue;
        }
        let lower = address.to_ascii_lowercase();
        let before_ok = start == 0 || is_exception_boundary(chars[start - 1]);
        let after_ok = end == chars.len() || is_exception_boundary(chars[end]);
        if (lower.ends_with("@users.noreply.github.com") || lower == "me@dakuar.com")
            && before_ok
            && after_ok
        {
            continue;
        }
        return true;
    }
    false
}

fn is_exception_boundary(character: char) -> bool {
    character.is_ascii_whitespace()
        || matches!(
            character,
            '<' | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\''
                | '`'
                | ':'
                | ','
                | ';'
                | '/'
                | '\\'
        )
}

fn is_local(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '%' | '+' | '-')
}

fn is_domain(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '.' | '-')
}

fn is_context_file(name: &str) -> bool {
    CONTEXT_FILES
        .iter()
        .any(|expected| name.eq_ignore_ascii_case(expected))
}

fn relative_path(root: &Path, path: &Path) -> Result<String, String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "Ruta fuera del directorio escaneado".to_string())?;
    if relative
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("Ruta de hallazgo inválida".into());
    }
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() {
        return Err("Ruta de hallazgo inválida".into());
    }
    Ok(text)
}

fn kind_order(kind: FindingKind) -> u8 {
    match kind {
        FindingKind::Secret => 0,
        FindingKind::Personal => 1,
        FindingKind::Context => 2,
    }
}

pub fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || (lower.starts_with(".env.") && lower != ".env.example")
        || lower == "credentials.json"
        || lower == "id_rsa"
        || lower == "id_ed25519"
        || lower.ends_with(".pem")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_secret_content_and_ignores_short_tokens() {
        assert!(contains_secret_content(concat!(
            "-----BEGIN ",
            "PRIVATE KEY-----"
        )));
        assert!(contains_secret_content(concat!(
            "token=gh",
            "p_1234567890abcdef"
        )));
        assert!(!contains_secret_content("ghp_short"));
        assert!(!contains_personal("autor@users.noreply.github.com"));
        assert!(contains_personal(concat!("persona", "@ejemplo.com")));
    }

    #[test]
    fn scans_parlamento_graph_nodes_and_extra_sections() {
        let dir = std::env::temp_dir().join(format!("pg-graph-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nodes = dir.join(".parlamento/graph/nodes/decisions");
        std::fs::create_dir_all(&nodes).unwrap();
        let node_toml = format!(
            "id = \"ADR-0099\"\n[[extra_sections]]\nheading = \"Notes\"\nbody = \"{}\"\n",
            concat!("C:/", "Users", "/alguien/secreto.txt")
        );
        std::fs::write(nodes.join("adr-0099.toml"), node_toml).unwrap();
        let findings = scan(&dir, false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(findings.iter().any(|f| {
            f.kind == FindingKind::Personal
                && f.path == ".parlamento/graph/nodes/decisions/adr-0099.toml"
        }));
    }
}
