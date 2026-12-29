//! Zero-token cross-project lessons store (`Plan 034` L-02..L-06).
//! Lives strictly outside Git (`PARLAMENTO_LESSONS_PATH`), uses a persisted local salt for
//! `project_hash`, enforces Rust privacy filtering against repo-name/path leaks, supports exact
//! retrieval bounded to `<= 3` lessons / `<= 600` chars, and purges noisy rules deterministically.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::budget::contains_api_key_pattern;
use crate::{Code, Fault, Res};

pub const LESSONS_ENV: &str = "PARLAMENTO_LESSONS_PATH";
pub const MAX_LESSONS: usize = 200;
pub const MAX_CONTEXT_LESSONS: usize = 3;
pub const MAX_CONTEXT_CHARS: usize = 600;
pub const TTL_DAYS: u64 = 180;
pub const TTL_SECS: u64 = TTL_DAYS * 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureKind {
    PathGlob,
    Topic,
    Command,
    ErrorRegex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LessonStatus {
    Draft,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lesson {
    pub id: String,
    pub project_hash: String,
    pub status: LessonStatus,
    pub signature_kind: SignatureKind,
    pub signature_pattern: String,
    pub remedy: String,
    #[serde(default)]
    pub shown: u32,
    #[serde(default)]
    pub prevented: u32,
    #[serde(default)]
    pub recurred: u32,
    #[serde(default)]
    pub dismissed: u32,
    pub created_at_epoch_secs: u64,
    #[serde(default)]
    pub last_prevented_epoch_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeReport {
    pub before: usize,
    pub after: usize,
    pub removed_noise: usize,
    pub removed_ttl: usize,
    pub removed_dedup: usize,
    pub removed_cap: usize,
}

#[derive(Debug)]
pub struct LessonStore {
    path: PathBuf,
    salt_path: PathBuf,
}

fn io(err: impl ToString) -> Fault {
    Fault::new(Code::Io, err.to_string())
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sha256_hex(input: &str) -> String {
    crate::hex_encode(&Sha256::digest(input.as_bytes()))
}

pub fn signature_id(kind: SignatureKind, pattern: &str) -> String {
    let kind_str = serde_json::to_string(&kind).unwrap_or_default();
    sha256_hex(&format!("{kind_str}:{}", pattern.trim().to_ascii_lowercase()))[..16].to_string()
}

/// Validates that a lesson does not leak secrets, personal paths, or origin repo identity (`L-02`).
pub fn validate_lesson_privacy(
    kind: SignatureKind,
    pattern: &str,
    remedy: &str,
    origin_repo_basename: Option<&str>,
) -> Res<()> {
    let pat = pattern.trim();
    let rem = remedy.trim();
    if pat.is_empty() || rem.is_empty() {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "lesson", "reason": "empty_pattern_or_remedy" }),
        ));
    }
    for (field, text) in [("signature", pat), ("remedy", rem)] {
        if parlamento_guard::contains_secret_content(text)
            || parlamento_guard::contains_personal(text)
            || contains_api_key_pattern(text)
        {
            return Err(Fault::new(
                Code::Leak,
                json!({ "at": field, "reason": "secret_or_personal_leak" }),
            ));
        }
        if let Some(repo) = origin_repo_basename {
            if parlamento_guard::contains_repo_identity(text, repo) {
                return Err(Fault::new(
                    Code::Leak,
                    json!({ "at": field, "reason": "origin_repo_name_leak" }),
                ));
            }
        }
    }
    if kind == SignatureKind::PathGlob && !is_generic_path_glob(pat) {
        return Err(Fault::new(
            Code::Leak,
            json!({ "at": "signature.path_glob", "reason": "non_generic_domain_path" }),
        ));
    }
    Ok(())
}

/// Restricts `path_glob` signatures to generic extension or tool-file patterns (e.g. `*.rs`,
/// `**/*.toml`, `Cargo.toml`, `package.json`), rejecting project-specific subdirectories.
fn is_generic_path_glob(pat: &str) -> bool {
    const ALLOWED_BASENAMES: &[&str] = &[
        "cargo.toml",
        "cargo.lock",
        "package.json",
        "tsconfig.json",
        "makefile",
        "dockerfile",
    ];
    let norm = pat.replace('\\', "/");
    if norm.starts_with('/') || norm.contains("..") {
        return false;
    }
    let lc = norm.to_ascii_lowercase();
    if ALLOWED_BASENAMES.contains(&lc.as_str()) {
        return true;
    }
    let tail = lc.strip_prefix("**/").unwrap_or(&lc);
    if tail.contains('/') {
        return false;
    }
    if ALLOWED_BASENAMES.contains(&tail) {
        return true;
    }
    tail.starts_with("*.") && tail.len() >= 3 && tail[2..].chars().all(|c| c.is_ascii_alphanumeric())
}

impl LessonStore {
    /// Opens the external lessons store, rejecting any path inside a Git worktree (`L-02`).
    pub fn open(path: &Path) -> Res<Self> {
        if parlamento_guard::is_inside_git_worktree(path) {
            return Err(Fault::new(
                Code::Leak,
                json!({ "at": "lessons.path", "reason": "git_worktree_forbidden" }),
            ));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        let salt_path = path.with_extension("salt");
        if !salt_path.exists() {
            let salt = sha256_hex(&format!("salt:{}:{}", std::process::id(), now_epoch_secs()));
            fs::write(&salt_path, format!("{salt}\n")).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&salt_path, fs::Permissions::from_mode(0o600));
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            salt_path,
        })
    }

    /// Resolves `PARLAMENTO_LESSONS_PATH` when set.
    pub fn open_from_env() -> Res<Option<Self>> {
        let Ok(raw) = std::env::var(LESSONS_ENV) else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Self::open(Path::new(trimmed)).map(Some)
    }

    /// Computes a stable cross-process `project_hash` using the persisted local salt (`L-02`).
    pub fn project_hash(&self, repo_path: &Path) -> Res<String> {
        let salt = fs::read_to_string(&self.salt_path).map_err(io)?;
        let key = format!("{}:{}", salt.trim(), repo_path.to_string_lossy());
        Ok(sha256_hex(&key)[..16].to_string())
    }

    pub fn list(&self) -> Res<Vec<Lesson>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        fs::read_to_string(&self.path)
            .map_err(io)?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Lesson>(l).map_err(io))
            .collect()
    }

    fn save(&self, lessons: &[Lesson]) -> Res<()> {
        let mut text = String::new();
        for lesson in lessons {
            let line = serde_json::to_string(lesson).map_err(io)?;
            if parlamento_guard::contains_secret_content(&line)
                || parlamento_guard::contains_personal(&line)
                || contains_api_key_pattern(&line)
            {
                return Err(Fault::new(Code::Leak, json!({ "at": "lessons.save" })));
            }
            text.push_str(&line);
            text.push('\n');
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        fs::write(&tmp, text).map_err(io)?;
        fs::rename(&tmp, &self.path).map_err(io)
    }

    /// Adds a validated lesson (`Active` or `Draft`), deduplicating by signature hash.
    pub fn add(
        &self,
        repo_path: &Path,
        status: LessonStatus,
        kind: SignatureKind,
        pattern: &str,
        remedy: &str,
        now_secs: u64,
    ) -> Res<Lesson> {
        let basename = repo_path.file_name().and_then(|n| n.to_str());
        validate_lesson_privacy(kind, pattern, remedy, basename)?;
        let id = signature_id(kind, pattern);
        let project_hash = self.project_hash(repo_path)?;
        let mut all = self.list()?;
        if let Some(existing) = all.iter_mut().find(|l| l.id == id) {
            existing.remedy = remedy.trim().to_string();
            if status == LessonStatus::Active {
                existing.status = LessonStatus::Active;
            }
            let out = existing.clone();
            self.save(&all)?;
            return Ok(out);
        }
        let lesson = Lesson {
            id,
            project_hash,
            status,
            signature_kind: kind,
            signature_pattern: pattern.trim().to_string(),
            remedy: remedy.trim().to_string(),
            shown: 0,
            prevented: 0,
            recurred: 0,
            dismissed: 0,
            created_at_epoch_secs: now_secs,
            last_prevented_epoch_secs: 0,
        };
        all.push(lesson.clone());
        self.save(&all)?;
        Ok(lesson)
    }

    /// Captures a deterministic `FAIL -> PASS` draft lesson at 0 tokens (`L-04`).
    pub fn capture_fail_to_pass(
        &self,
        repo_path: &Path,
        operation_label: &str,
        failure_summary: &str,
        now_secs: u64,
    ) -> Res<Lesson> {
        let basename = repo_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let clean_pattern = sanitize_generic_signature(operation_label, basename);
        let clean_remedy = format!(
            "Verificar causa resuelta en `{clean_pattern}` antes de cerrar cambios (transicion FAIL->PASS)."
        );
        let _ = failure_summary;
        self.add(
            repo_path,
            LessonStatus::Draft,
            SignatureKind::Command,
            &clean_pattern,
            &clean_remedy,
            now_secs,
        )
    }

    pub fn confirm(&self, id: &str) -> Res<Option<Lesson>> {
        let mut all = self.list()?;
        let Some(item) = all.iter_mut().find(|l| l.id == id) else {
            return Ok(None);
        };
        item.status = LessonStatus::Active;
        let out = item.clone();
        self.save(&all)?;
        Ok(Some(out))
    }

    pub fn dismiss(&self, id: &str) -> Res<Option<Lesson>> {
        let mut all = self.list()?;
        let Some(item) = all.iter_mut().find(|l| l.id == id) else {
            return Ok(None);
        };
        item.dismissed = item.dismissed.saturating_add(1);
        let out = item.clone();
        self.save(&all)?;
        Ok(Some(out))
    }

    /// Exact retrieval for `parlamento_context` (`L-05`): only `Active` `PathGlob` / `Topic`
    /// matches, bounded to `<= 3` lessons and `<= 600` chars; returns `[]` on no match.
    pub fn match_context(&self, paths: &[String], topics: &[String]) -> Res<Vec<Lesson>> {
        let mut all = self.list()?;
        let norm_topics: Vec<String> = topics
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let mut matched_ids = Vec::new();
        let mut total_chars = 0usize;

        for lesson in &all {
            if lesson.status != LessonStatus::Active {
                continue;
            }
            let hit = match lesson.signature_kind {
                SignatureKind::Topic => norm_topics
                    .iter()
                    .any(|t| t == &lesson.signature_pattern.to_ascii_lowercase()),
                SignatureKind::PathGlob => paths
                    .iter()
                    .any(|p| path_matches_generic_glob(p, &lesson.signature_pattern)),
                SignatureKind::Command | SignatureKind::ErrorRegex => false,
            };
            if hit {
                let len = lesson.remedy.chars().count();
                if matched_ids.len() < MAX_CONTEXT_LESSONS && total_chars + len <= MAX_CONTEXT_CHARS {
                    total_chars += len;
                    matched_ids.push(lesson.id.clone());
                }
            }
        }

        let mut out = Vec::with_capacity(matched_ids.len());
        if !matched_ids.is_empty() {
            for lesson in &mut all {
                if matched_ids.contains(&lesson.id) {
                    lesson.shown = lesson.shown.saturating_add(1);
                    out.push(lesson.clone());
                }
            }
            self.save(&all)?;
        }
        Ok(out)
    }

    /// Failure-only trigger for `Command` and `ErrorRegex` signatures (`L-05`).
    pub fn match_failure(&self, command: &str, error_text: &str) -> Res<Vec<Lesson>> {
        let mut all = self.list()?;
        let cmd_lc = command.trim().to_ascii_lowercase();
        let err_lc = error_text.to_ascii_lowercase();
        let mut matched_ids = Vec::new();
        for lesson in &all {
            if lesson.status != LessonStatus::Active {
                continue;
            }
            let pat_lc = lesson.signature_pattern.to_ascii_lowercase();
            let hit = match lesson.signature_kind {
                SignatureKind::Command => !cmd_lc.is_empty() && cmd_lc.contains(&pat_lc),
                SignatureKind::ErrorRegex => !err_lc.is_empty() && err_lc.contains(&pat_lc),
                SignatureKind::PathGlob | SignatureKind::Topic => false,
            };
            if hit && matched_ids.len() < MAX_CONTEXT_LESSONS {
                matched_ids.push(lesson.id.clone());
            }
        }
        let mut out = Vec::with_capacity(matched_ids.len());
        if !matched_ids.is_empty() {
            for lesson in &mut all {
                if matched_ids.contains(&lesson.id) {
                    lesson.shown = lesson.shown.saturating_add(1);
                    out.push(lesson.clone());
                }
            }
            self.save(&all)?;
        }
        Ok(out)
    }

    /// Deterministic idempotent purge with injectable clock (`L-06`):
    /// - Removes `shown >= 5 && prevented == 0` or `dismissed >= 2`.
    /// - Removes lessons older than 180 days without prevention.
    /// - Deduplicates by signature hash and caps at 200 by `prevented / shown.max(1)`.
    pub fn purge(&self, now_secs: u64) -> Res<PurgeReport> {
        let all = self.list()?;
        let before = all.len();
        let mut dedup: BTreeMap<String, Lesson> = BTreeMap::new();
        let mut removed_dedup = 0usize;
        for lesson in all {
            if dedup.contains_key(&lesson.id) {
                removed_dedup += 1;
            } else {
                dedup.insert(lesson.id.clone(), lesson);
            }
        }

        let mut kept = Vec::new();
        let mut removed_noise = 0usize;
        let mut removed_ttl = 0usize;
        for (_, lesson) in dedup {
            if (lesson.shown >= 5 && lesson.prevented == 0) || lesson.dismissed >= 2 {
                removed_noise += 1;
                continue;
            }
            let ref_ts = if lesson.last_prevented_epoch_secs > 0 {
                lesson.last_prevented_epoch_secs
            } else {
                lesson.created_at_epoch_secs
            };
            if lesson.prevented == 0 && now_secs.saturating_sub(ref_ts) > TTL_SECS {
                removed_ttl += 1;
                continue;
            }
            kept.push(lesson);
        }

        let mut removed_cap = 0usize;
        if kept.len() > MAX_LESSONS {
            kept.sort_by(|a, b| {
                let ra = a.prevented as f64 / a.shown.max(1) as f64;
                let rb = b.prevented as f64 / b.shown.max(1) as f64;
                rb.total_cmp(&ra).then_with(|| a.id.cmp(&b.id))
            });
            removed_cap = kept.len() - MAX_LESSONS;
            kept.truncate(MAX_LESSONS);
        }

        self.save(&kept)?;
        Ok(PurgeReport {
            before,
            after: kept.len(),
            removed_noise,
            removed_ttl,
            removed_dedup,
            removed_cap,
        })
    }
}

fn sanitize_generic_signature(raw: &str, repo_basename: &str) -> String {
    let base = raw.trim().to_ascii_lowercase();
    let cleaned = if repo_basename.len() >= 3 {
        base.replace(&repo_basename.to_ascii_lowercase(), "repo")
    } else {
        base
    };
    if cleaned.is_empty() {
        "inquisitor-check".to_string()
    } else {
        cleaned
    }
}

fn path_matches_generic_glob(path: &str, pattern: &str) -> bool {
    let norm_path = path.replace('\\', "/").to_ascii_lowercase();
    let norm_pat = pattern.replace('\\', "/").to_ascii_lowercase();
    let tail = norm_pat.strip_prefix("**/").unwrap_or(&norm_pat);
    if let Some(ext) = tail.strip_prefix("*.") {
        norm_path.ends_with(&format!(".{ext}"))
    } else {
        norm_path == tail || norm_path.ends_with(&format!("/{tail}"))
    }
}
