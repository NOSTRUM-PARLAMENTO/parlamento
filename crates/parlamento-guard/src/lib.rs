pub mod git;

use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use ignore::WalkBuilder;
use memchr::{memchr, memchr2_iter, memchr3_iter};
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

/// Priority-ordered labels matching `SECRET_MARKERS` (0..5) then `SECRET_PATTERNS` (5..13).
const SECRET_LABELS: [&str; 13] = [
    "access key de AWS",                // 0: AKIA
    "token de GitHub",                  // 1: ghp_
    "token de GitHub",                  // 2: github_pat_
    "clave de Anthropic",               // 3: sk-ant-
    "clave de OpenAI",                  // 4: sk-proj-
    "clave privada",                    // 5: -----BEGIN ... PRIVATE KEY-----
    "access key de AWS",                // 6: ASIA
    "token de GitHub",                  // 7: gh[ousr]_
    "clave de OpenAI",                  // 8: sk-{32}
    "clave de Google",                  // 9: AIza
    "token de Slack",                   // 10: xox[abprs]-
    "clave de Stripe",                  // 11: [rs]k_live_
    "credencial asignada en el código", // 12: assigned credential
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
    let mut files = Vec::new();
    if let Some(git_files) = git_unignored_files(root) {
        collect_git_files(root, &git_files, publish, &mut findings, &mut files)?;
    } else {
        collect_walk(root, publish, &mut findings, &mut files)?;
    }

    let threads = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(4);
    if threads > 1 && files.len() >= 128 {
        let chunk_size = files.len().div_ceil(threads);
        let per_thread: Result<Vec<Vec<Finding>>, String> = std::thread::scope(|s| {
            let handles: Vec<_> = files
                .chunks(chunk_size.max(1))
                .map(|slice| {
                    s.spawn(move || -> Result<Vec<Finding>, String> {
                        let mut local = Vec::new();
                        let mut scratch = FileScratch::new();
                        for (path, relative) in slice {
                            scan_file_content(path, relative, &mut local, &mut scratch)?;
                        }
                        Ok(local)
                    })
                })
                .collect();
            let mut all = Vec::with_capacity(handles.len());
            for handle in handles {
                all.push(handle.join().map_err(|_| "worker panic".to_string())??);
            }
            Ok(all)
        });
        for mut local in per_thread? {
            findings.append(&mut local);
        }
    } else {
        let mut scratch = FileScratch::new();
        for (path, relative) in &files {
            scan_file_content(path, relative, &mut findings, &mut scratch)?;
        }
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
    let bytes = text.as_bytes();
    let mut findings = Vec::new();
    if scan_secrets_bytes(bytes, true).is_some() {
        findings.push(Finding {
            kind: FindingKind::Secret,
            path: label.to_string(),
            detail: "patrón de credencial o llave en contenido".into(),
        });
    }
    if contains_personal_bytes(bytes) {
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
        entries.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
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
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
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

fn collect_git_files(
    root: &Path,
    files: &[String],
    publish: bool,
    findings: &mut Vec<Finding>,
    work: &mut Vec<(PathBuf, String)>,
) -> Result<(), String> {
    let mut docs_flagged = false;
    for relative in files {
        let mut parts = relative.split('/');
        if parts.clone().any(|segment| SKIP_DIRS.contains(&segment)) {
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
        work.push((path, relative));
    }
    Ok(())
}

/// Without `.git`, `.gitignore` still applies: a folder outside Git keeps data and tools there.
fn collect_walk(
    root: &Path,
    publish: bool,
    findings: &mut Vec<Finding>,
    work: &mut Vec<(PathBuf, String)>,
) -> Result<(), String> {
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
            work.push((path.to_path_buf(), relative));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16(fn([u8; 2]) -> u16),
}

struct FileScratch {
    raw: Vec<u8>,
    pending: Vec<u8>,
}

impl FileScratch {
    fn new() -> Self {
        Self {
            raw: vec![0u8; BLOCK],
            pending: Vec::with_capacity(BLOCK + OVERLAP),
        }
    }
}

fn scan_file_content(
    path: &Path,
    relative: &str,
    findings: &mut Vec<Finding>,
    scratch: &mut FileScratch,
) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    scratch.pending.clear();
    let mut encoding = None;
    let mut found_secret = false;
    let mut found_personal = false;

    loop {
        let mut n = 0usize;
        while n < BLOCK {
            match file.read(&mut scratch.raw[n..BLOCK]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
        let last = n < BLOCK;
        let raw = &scratch.raw[..n];
        let kind = match encoding {
            Some(kind) => kind,
            None => {
                let kind = match raw.get(..2) {
                    Some([0xFF, 0xFE]) => Encoding::Utf16(u16::from_le_bytes),
                    Some([0xFE, 0xFF]) => Encoding::Utf16(u16::from_be_bytes),
                    _ if memchr(0, raw).is_some() => return Ok(()),
                    _ => Encoding::Utf8,
                };
                *encoding.insert(kind)
            }
        };
        match kind {
            Encoding::Utf8 => scratch.pending.extend_from_slice(raw),
            Encoding::Utf16(decode) => {
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|pair| decode([pair[0], pair[1]]))
                    .collect();
                scratch
                    .pending
                    .extend_from_slice(String::from_utf16_lossy(&units).as_bytes());
            }
        }
        let end = if last {
            scratch.pending.len()
        } else {
            whitespace_before(&scratch.pending, scratch.pending.len())
        };
        let window = &scratch.pending[..end];
        if !found_secret && scan_secrets_bytes(window, true).is_some() {
            found_secret = true;
            findings.push(Finding {
                kind: FindingKind::Secret,
                path: relative.to_string(),
                detail: "patrón de credencial o llave en contenido".into(),
            });
        }
        if !found_personal && contains_personal_bytes(window) {
            found_personal = true;
            findings.push(Finding {
                kind: FindingKind::Personal,
                path: relative.to_string(),
                detail: "correo o ruta de usuario".into(),
            });
        }
        if (found_secret && found_personal) || last {
            return Ok(());
        }
        let start = whitespace_before(&scratch.pending, end.saturating_sub(OVERLAP));
        if start > 0 {
            scratch.pending.drain(..start);
        }
    }
}

fn whitespace_before(bytes: &[u8], limit: usize) -> usize {
    let floor = limit.saturating_sub(OVERLAP);
    bytes[floor..limit]
        .iter()
        .rposition(u8::is_ascii_whitespace)
        .map_or(limit, |offset| floor + offset)
}

#[inline(always)]
fn is_ascii_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline(always)]
fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[inline(always)]
fn is_regex_space(b: u8) -> bool {
    b == b' ' || (0x09..=0x0D).contains(&b)
}

#[inline(always)]
fn is_word_boundary_before(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || !is_ascii_word(bytes[pos - 1])
}

#[inline(always)]
fn is_word_boundary_after(bytes: &[u8], pos: usize) -> bool {
    // Semántica exacta de `(?-u:\b)`: hay límite si el byte anterior y el siguiente difieren en
    // «palabra». Una clave puede terminar en `-` (no palabra) seguida de una letra.
    let before = pos > 0 && is_ascii_word(bytes[pos - 1]);
    let after = pos < bytes.len() && is_ascii_word(bytes[pos]);
    before != after
}

#[inline(always)]
fn has_n_token_chars(bytes: &[u8], start: usize, n: usize) -> bool {
    bytes
        .get(start..start + n)
        .is_some_and(|s| s.iter().all(|&b| is_token_char(b)))
}

#[inline(always)]
fn has_n_alnum(bytes: &[u8], start: usize, n: usize) -> bool {
    bytes
        .get(start..start + n)
        .is_some_and(|s| s.iter().all(u8::is_ascii_alphanumeric))
}

#[inline(always)]
fn has_n_upper_alnum(bytes: &[u8], start: usize, n: usize) -> bool {
    bytes
        .get(start..start + n)
        .is_some_and(|s| s.iter().all(|&b| b.is_ascii_digit() || b.is_ascii_uppercase()))
}

#[inline(always)]
fn has_n_alnum_dash(bytes: &[u8], start: usize, n: usize) -> bool {
    bytes
        .get(start..start + n)
        .is_some_and(|s| s.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-'))
}

#[inline]
fn match_private_key_at(bytes: &[u8], pos: usize) -> bool {
    const PREFIX: &[u8] = concat!("-----BEG", "IN ").as_bytes();
    const SUFFIX: &[u8] = concat!("PRIVATE ", "KEY-----").as_bytes();
    let Some(rest) = bytes.get(pos..) else {
        return false;
    };
    if !rest.starts_with(PREFIX) {
        return false;
    }
    let mut cur = &rest[PREFIX.len()..];
    for opt in [
        b"RSA ".as_slice(),
        b"EC ".as_slice(),
        b"OPENSSH ".as_slice(),
        b"DSA ".as_slice(),
        b"PGP ".as_slice(),
        b"ENCRYPTED ".as_slice(),
    ] {
        if let Some(after) = cur.strip_prefix(opt) {
            cur = after;
            break;
        }
    }
    cur.starts_with(SUFFIX)
}

#[inline]
fn match_assigned_cred_at(bytes: &[u8], sep: usize) -> bool {
    let len = bytes.len();
    let mut f = sep + 1;
    while f < len && is_regex_space(bytes[f]) {
        f += 1;
    }
    if f >= len || (bytes[f] != b'"' && bytes[f] != b'\'') {
        return false;
    }
    let val_start = f + 1;
    if val_start + 12 > len {
        return false;
    }

    let mut b = sep;
    while b > 0 && is_regex_space(bytes[b - 1]) {
        b -= 1;
    }
    if b > 0 && (bytes[b - 1] == b'"' || bytes[b - 1] == b'\'') {
        b -= 1;
    }
    if b < 5 {
        return false;
    }

    let check_kw = |kw: &[u8]| -> bool {
        if b < kw.len() {
            return false;
        }
        let start = b - kw.len();
        if !is_word_boundary_before(bytes, start) {
            return false;
        }
        bytes[start..b].iter().zip(kw.iter()).all(|(&actual, &expected)| {
            if expected.is_ascii_lowercase() {
                actual.to_ascii_lowercase() == expected
            } else {
                actual == expected
            }
        })
    };

    let kw_ok = match bytes[b - 1].to_ascii_lowercase() {
        b'y' => check_kw(b"api_key") || check_kw(b"api-key") || check_kw(b"apikey"),
        b't' => check_kw(b"secret"),
        b'n' => check_kw(b"token"),
        b'd' => check_kw(b"password") || check_kw(b"passwd"),
        b'a' => check_kw(concat!("contrase\u{00f1}", "a").as_bytes()),
        _ => false,
    };
    if !kw_ok {
        return false;
    }

    let mut count = 0usize;
    let mut pos = val_start;
    while pos < len && count < 513 {
        let c = bytes[pos];
        if c == b'"' || c == b'\'' || is_regex_space(c) {
            break;
        }
        count += 1;
        pos += 1;
    }
    if count >= 513 {
        return true;
    }
    count >= 12 && pos < len && (bytes[pos] == b'"' || bytes[pos] == b'\'')
}

#[inline]
fn check_prefix_secret_at(bytes: &[u8], i: usize, best: &mut usize) -> bool {
    let len = bytes.len();
    let mut matched = false;
    match bytes[i] {
        b'A' => {
            if *best > 0
                && i + 16 <= len
                && bytes[i + 1] == b'K'
                && bytes[i + 2] == b'I'
                && bytes[i + 3] == b'A'
                && has_n_token_chars(bytes, i + 4, 12)
            {
                *best = 0;
                return true;
            }
            if *best > 6
                && i + 20 <= len
                && bytes[i + 1] == b'S'
                && bytes[i + 2] == b'I'
                && bytes[i + 3] == b'A'
                && is_word_boundary_before(bytes, i)
                && has_n_upper_alnum(bytes, i + 4, 16)
                && is_word_boundary_after(bytes, i + 20)
            {
                *best = 6;
                matched = true;
            }
            if *best > 9
                && i + 39 <= len
                && bytes[i + 1] == b'I'
                && bytes[i + 2] == b'z'
                && bytes[i + 3] == b'a'
                && is_word_boundary_before(bytes, i)
                && has_n_token_chars(bytes, i + 4, 35)
                && is_word_boundary_after(bytes, i + 39)
            {
                *best = 9;
                matched = true;
            }
        }
        b'_' => {
            if *best > 1
                && i >= 3
                && bytes[i - 3] == b'g'
                && bytes[i - 2] == b'h'
                && bytes[i - 1] == b'p'
                && has_n_token_chars(bytes, i + 1, 12)
            {
                *best = 1;
                matched = true;
            }
            if *best > 2
                && i >= 10
                && &bytes[i - 10..i] == concat!("github", "_pat").as_bytes()
                && has_n_token_chars(bytes, i + 1, 12)
            {
                *best = 2;
                matched = true;
            }
            if *best > 7
                && i >= 3
                && bytes[i - 3] == b'g'
                && bytes[i - 2] == b'h'
                && matches!(bytes[i - 1], b'o' | b'u' | b's' | b'r')
                && is_word_boundary_before(bytes, i - 3)
                && has_n_alnum(bytes, i + 1, 36)
            {
                *best = 7;
                matched = true;
            }
            if *best > 11
                && i >= 2
                && matches!(bytes[i - 2], b'r' | b's')
                && bytes[i - 1] == b'k'
                && i + 26 <= len
                && &bytes[i + 1..i + 6] == b"live_"
                && is_word_boundary_before(bytes, i - 2)
                && has_n_alnum(bytes, i + 6, 20)
            {
                *best = 11;
                matched = true;
            }
        }
        b'-' => {
            if i >= 2 && bytes[i - 2] == b's' && bytes[i - 1] == b'k' {
                if *best > 3
                    && i + 17 <= len
                    && &bytes[i + 1..i + 5] == b"ant-"
                    && has_n_token_chars(bytes, i + 5, 12)
                {
                    *best = 3;
                    matched = true;
                }
                if *best > 4
                    && i + 18 <= len
                    && &bytes[i + 1..i + 6] == b"proj-"
                    && has_n_token_chars(bytes, i + 6, 12)
                {
                    *best = 4;
                    matched = true;
                }
                if *best > 8
                    && is_word_boundary_before(bytes, i - 2)
                    && has_n_token_chars(bytes, i + 1, 32)
                {
                    *best = 8;
                    matched = true;
                }
            }
            if *best > 5 && i + 5 <= len && bytes[i + 1] == b'-' && match_private_key_at(bytes, i) {
                *best = 5;
                matched = true;
            }
            if *best > 10
                && i >= 4
                && &bytes[i - 4..i - 1] == b"xox"
                && matches!(bytes[i - 1], b'a' | b'b' | b'p' | b'r' | b's')
                && is_word_boundary_before(bytes, i - 4)
                && has_n_alnum_dash(bytes, i + 1, 10)
            {
                *best = 10;
                matched = true;
            }
        }
        _ => {}
    }
    matched
}

fn scan_secrets_bytes(bytes: &[u8], stop_first: bool) -> Option<&'static str> {
    let mut best = 13usize;

    for i in memchr3_iter(b'A', b'_', b'-', bytes) {
        if check_prefix_secret_at(bytes, i, &mut best) && (stop_first || best == 0) {
            return Some(SECRET_LABELS[best]);
        }
    }
    if best == 13 {
        for i in memchr2_iter(b':', b'=', bytes) {
            if match_assigned_cred_at(bytes, i) {
                return Some(SECRET_LABELS[12]);
            }
        }
    }
    (best < 13).then(|| SECRET_LABELS[best])
}

pub fn contains_secret_content(text: &str) -> bool {
    scan_secrets_bytes(text.as_bytes(), true).is_some()
}

pub fn secret_kind(text: &str) -> Option<&'static str> {
    scan_secrets_bytes(text.as_bytes(), false)
}

#[inline(always)]
fn is_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

#[inline(always)]
fn is_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

#[inline(always)]
fn is_exception_boundary_byte(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'<' | b'>'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'"'
                | b'\''
                | b'`'
                | b':'
                | b','
                | b';'
                | b'/'
                | b'\\'
        )
}

#[inline]
fn check_home_path_at(bytes: &[u8], i: usize) -> bool {
    let len = bytes.len();
    if bytes[i] == b'/' {
        if i + 7 <= len
            && bytes[i + 6] == b'/'
            && bytes[i + 1..i + 6].eq_ignore_ascii_case(concat!("us", "ers").as_bytes())
        {
            return true;
        }
        if i + 6 <= len
            && bytes[i + 5] == b'/'
            && bytes[i + 1..i + 5].eq_ignore_ascii_case(concat!("ho", "me").as_bytes())
        {
            return true;
        }
    } else {
        if i >= 1
            && bytes[i - 1] == b':'
            && i + 7 <= len
            && bytes[i + 6] == b'\\'
            && bytes[i + 1..i + 6].eq_ignore_ascii_case(concat!("us", "ers").as_bytes())
        {
            return true;
        }
        if i + 6 <= len
            && bytes[i + 5] == b'\\'
            && bytes[i + 1..i + 5].eq_ignore_ascii_case(concat!("ho", "me").as_bytes())
        {
            return true;
        }
    }
    false
}

#[inline]
fn check_email_at(bytes: &[u8], at: usize) -> bool {
    if at == 0 {
        return false;
    }
    let len = bytes.len();
    let mut start = at;
    while start > 0 && is_local_byte(bytes[start - 1]) {
        start -= 1;
    }
    if start == at {
        return false;
    }
    let mut end = at + 1;
    while end < len && is_domain_byte(bytes[end]) {
        end += 1;
    }
    if end == at + 1 {
        return false;
    }
    let domain = &bytes[at + 1..end];
    let Some(dot) = domain.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let tld = &domain[dot + 1..];
    if tld.len() < 2 || !tld.iter().all(u8::is_ascii_alphabetic) {
        return false;
    }
    if CONTEXT_FILES.iter().any(|&cf| cf.as_bytes() == domain) {
        return false;
    }
    let before_ok = start == 0 || is_exception_boundary_byte(bytes[start - 1]);
    let after_ok = end == len || is_exception_boundary_byte(bytes[end]);
    !(before_ok
        && after_ok
        && (domain.eq_ignore_ascii_case(concat!("users.noreply.", "github.com").as_bytes())
            || bytes[start..end].eq_ignore_ascii_case(concat!("me", "@dakuar", ".com").as_bytes())))
}

fn contains_personal_bytes(bytes: &[u8]) -> bool {
    for i in memchr3_iter(b'/', b'\\', b'@', bytes) {
        if bytes[i] == b'@' {
            if check_email_at(bytes, i) {
                return true;
            }
        } else if check_home_path_at(bytes, i) {
            return true;
        }
    }
    false
}

pub fn contains_personal(text: &str) -> bool {
    contains_personal_bytes(text.as_bytes())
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
        assert!(contains_secret_content(concat!("-----BEGIN ", "PRIVATE KEY-----")));
        assert!(contains_secret_content(concat!("token=gh", "p_1234567890abcdef")));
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
