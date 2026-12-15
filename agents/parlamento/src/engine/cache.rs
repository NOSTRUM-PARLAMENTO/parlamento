use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::graph_ops::CheckReport;

pub const CHECK_CACHE_FILE: &str = "check-cache.jsonl";
pub const RECEIPT_CACHE_FILE: &str = "receipt-cache.jsonl";
pub const PRECEDENTS_FILE: &str = "precedents.jsonl";

pub const CHECK_CACHE_CAP: usize = 500;
pub const RECEIPT_CACHE_CAP: usize = 500;
pub const PRECEDENTS_CAP: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckCacheKey {
    pub graph_hash: String,
    pub rules_source_hash: String,
    pub wasm_hash: String,
    pub tree_hash: String,
    pub touched_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckCacheEntry {
    pub key: CheckCacheKey,
    pub report: CheckReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptCacheKey {
    pub chamber: String,
    pub track: String,
    pub committee: String,
    pub artifact_hash: String,
    pub context_hash: String,
    pub skills_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedReceipt {
    pub key: ReceiptCacheKey,
    pub verdict: String,
    pub summary: String,
    pub findings: Vec<String>,
    pub payload: serde_json::Value,
    pub positive_silence: bool,
    pub guillotine_triggered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrecedentEntry {
    pub date: String,
    pub plan_slug: String,
    pub plan_title: String,
    pub track: String,
    pub committee: String,
    pub verdict: String,
    pub residual_risk_score: i64,
    pub requires_adr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adr_slug: Option<String>,
    pub summary: String,
    pub accepted_tasks_count: usize,
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CasLine<T> {
    entry_hash: String,
    entry: T,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn hash_touched_paths(touched_paths: &[String]) -> String {
    let mut sorted = touched_paths.to_vec();
    sorted.sort();
    sorted.dedup();
    let json = serde_json::to_string(&sorted).unwrap_or_else(|_| "[]".to_string());
    sha256_hex(json.as_bytes())
}

/// Resuelve `<git-common-dir>/parlamento/` para el repositorio indicado.
/// Devuelve `None` si `repo_root` no pertenece a un repositorio git.
pub fn cache_dir_for_repo(repo_root: &Path) -> Option<PathBuf> {
    parlamento_guard::git::git_common_dir(repo_root)
        .ok()
        .map(|common| common.join("parlamento"))
}

fn guard_no_leak(label: &str, serialized_entry: &str) -> Result<(), String> {
    let findings = parlamento_guard::scan_text(label, serialized_entry);
    if findings.is_empty() {
        return Ok(());
    }
    let summary = findings
        .iter()
        .take(3)
        .map(|f| f.detail.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!(
        "E_LEAK: escritura bloqueada en caché `{label}` ({} hallazgos: {summary})",
        findings.len()
    ))
}

fn read_verified_entries<T: Serialize + DeserializeOwned>(path: &Path) -> Vec<T> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(cas) = serde_json::from_str::<CasLine<T>>(trimmed) else {
            continue;
        };
        let Ok(entry_json) = serde_json::to_string(&cas.entry) else {
            continue;
        };
        if sha256_hex(entry_json.as_bytes()) == cas.entry_hash {
            entries.push(cas.entry);
        }
    }
    entries
}

fn append_cas_entry<T: Serialize + DeserializeOwned>(
    cache_dir: &Path,
    file_name: &str,
    entry: T,
    cap: usize,
) -> Result<String, String> {
    let entry_json = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
    guard_no_leak(file_name, &entry_json)?;
    let entry_hash = sha256_hex(entry_json.as_bytes());

    fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let path = cache_dir.join(file_name);

    let mut existing = read_verified_entries::<T>(&path);
    existing.push(entry);
    if existing.len() > cap {
        let drain_count = existing.len() - cap;
        existing.drain(..drain_count);
    }

    let mut buf = String::new();
    for item in existing {
        let item_json = serde_json::to_string(&item).map_err(|e| e.to_string())?;
        let hash = sha256_hex(item_json.as_bytes());
        let line = serde_json::to_string(&CasLine {
            entry_hash: hash,
            entry: item,
        })
        .map_err(|e| e.to_string())?;
        buf.push_str(&line);
        buf.push('\n');
    }

    let tmp_path = cache_dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    fs::write(&tmp_path, buf).map_err(|e| e.to_string())?;
    if fs::rename(&tmp_path, &path).is_err() {
        fs::write(&path, fs::read(&tmp_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&tmp_path);
    }

    Ok(entry_hash)
}

pub fn lookup_check(cache_dir: &Path, key: &CheckCacheKey) -> Option<CheckReport> {
    let entries = read_verified_entries::<CheckCacheEntry>(&cache_dir.join(CHECK_CACHE_FILE));
    entries
        .into_iter()
        .rev()
        .find(|item| &item.key == key)
        .map(|item| item.report)
}

pub fn store_check(
    cache_dir: &Path,
    key: CheckCacheKey,
    report: CheckReport,
) -> Result<String, String> {
    append_cas_entry(
        cache_dir,
        CHECK_CACHE_FILE,
        CheckCacheEntry { key, report },
        CHECK_CACHE_CAP,
    )
}

pub fn lookup_receipt(cache_dir: &Path, key: &ReceiptCacheKey) -> Option<CachedReceipt> {
    let entries = read_verified_entries::<CachedReceipt>(&cache_dir.join(RECEIPT_CACHE_FILE));
    entries.into_iter().rev().find(|item| &item.key == key)
}

pub fn store_receipt(cache_dir: &Path, entry: CachedReceipt) -> Result<String, String> {
    append_cas_entry(cache_dir, RECEIPT_CACHE_FILE, entry, RECEIPT_CACHE_CAP)
}

pub fn store_precedent(cache_dir: &Path, entry: PrecedentEntry) -> Result<String, String> {
    append_cas_entry(cache_dir, PRECEDENTS_FILE, entry, PRECEDENTS_CAP)
}

pub fn list_precedents(cache_dir: &Path) -> Vec<PrecedentEntry> {
    read_verified_entries::<PrecedentEntry>(&cache_dir.join(PRECEDENTS_FILE))
}

pub fn extract_keywords(text: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
        let token = raw.trim_matches(|c| c == '-' || c == '_').to_ascii_lowercase();
        if token.len() >= 3 && !is_stopword(&token) {
            set.insert(token);
        }
    }
    set.into_iter().take(24).collect()
}

pub fn search_precedents(cache_dir: &Path, query: &str, limit: usize) -> Vec<PrecedentEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let query_tokens: BTreeSet<String> = extract_keywords(query).into_iter().collect();
    if query_tokens.is_empty() {
        return Vec::new();
    }
    let entries = list_precedents(cache_dir);
    let mut scored: Vec<(usize, usize, PrecedentEntry)> = entries
        .into_iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let mut haystack = BTreeSet::new();
            for kw in &entry.keywords {
                haystack.insert(kw.to_ascii_lowercase());
            }
            for kw in extract_keywords(&format!(
                "{} {} {}",
                entry.plan_slug, entry.plan_title, entry.summary
            )) {
                haystack.insert(kw);
            }
            let overlap = query_tokens.intersection(&haystack).count();
            (overlap > 0).then_some((overlap, idx, entry))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    scored.into_iter().take(limit).map(|(_, _, e)| e).collect()
}

fn is_stopword(word: &str) -> bool {
    matches!(
        word,
        "con" | "del" | "las" | "los" | "para" | "por" | "que" | "sin" | "una" | "uno"
            | "the" | "and" | "for" | "with" | "from" | "that" | "this" | "into"
    )
}
