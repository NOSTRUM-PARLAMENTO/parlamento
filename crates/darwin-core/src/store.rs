use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::archive::{Elite, MapElitesArchive};
use crate::budget::Mode;
use crate::fitness::{Fitness, Run};
use crate::gates::GenerationScore;
use crate::mutate::Variant;
use crate::perturb::reject_adversarial_runs;
use crate::{Code, Fault, Res};

pub const DEFAULT_FOSSIL_CAP: usize = 256;
pub const GUARD_REJECTS_FILE: &str = "guard_rejects.jsonl";
pub const GENERATIONS_FILE: &str = "generations.jsonl";
const LOCK_FILE: &str = ".darwin.lock";
const STALE_LOCK_SECS: u64 = 60;
const LOCK_TIMEOUT_MS: u64 = 30_000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn process_locks() -> &'static Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

struct FileLockGuard {
    path: PathBuf,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Portable exclusive directory lock (`Plan 038` T1, MSRV 1.82 compatible, Unix + Windows).
/// Serializes threads in-process via a per-directory `Mutex` and processes via atomic
/// `create_new(true)` on `.darwin.lock` with bounded backoff and stale-lock recovery.
pub(crate) fn with_dir_lock<T, F>(dir: &Path, f: F) -> Res<T>
where
    F: FnOnce() -> Res<T>,
{
    fs::create_dir_all(dir).map_err(io)?;
    let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let dir_mutex = {
        let mut map = process_locks()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    };
    let _thread_guard = dir_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let lock_path = dir.join(LOCK_FILE);
    let mut waited_ms: u64 = 0;
    let mut backoff_ms: u64 = 1;
    let _file_guard = loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let _ = writeln!(file, "pid={} ts={}", std::process::id(), ts);
                break FileLockGuard { path: lock_path };
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::metadata(&lock_path) {
                    if let Ok(modified) = meta.modified() {
                        if let Ok(age) = SystemTime::now().duration_since(modified) {
                            if age.as_secs() >= STALE_LOCK_SECS {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                }
                if waited_ms >= LOCK_TIMEOUT_MS {
                    return Err(Fault::new(
                        Code::Io,
                        format!("timed out waiting for exclusive lock {}", lock_path.display()),
                    ));
                }
                std::thread::sleep(Duration::from_millis(backoff_ms));
                waited_ms = waited_ms.saturating_add(backoff_ms);
                backoff_ms = (backoff_ms * 2).min(20);
            }
            Err(err) => return Err(io(err)),
        }
    };

    f()
}

/// Deterministic rejection / fossil cause enum persisted in `guard_rejects.jsonl` (`Plan 035` MC-B2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    Syntax,
    MissingSlot,
    ImmutablePath,
    DisallowedPath,
    Leak,
    RegressionEl,
    RegressionA,
    RegressionW,
    RegressionEf,
    FossilResurrection,
}

impl RejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::MissingSlot => "missing_slot",
            Self::ImmutablePath => "immutable_path",
            Self::DisallowedPath => "disallowed_path",
            Self::Leak => "leak",
            Self::RegressionEl => "regression_el",
            Self::RegressionA => "regression_a",
            Self::RegressionW => "regression_w",
            Self::RegressionEf => "regression_ef",
            Self::FossilResurrection => "fossil_resurrection",
        }
    }

    pub fn from_breach_code(code: Code) -> Self {
        match code {
            Code::Slot => Self::MissingSlot,
            Code::Immutable => Self::ImmutablePath,
            Code::Allow => Self::DisallowedPath,
            Code::Leak => Self::Leak,
            _ => Self::Syntax,
        }
    }

    pub fn from_fitness_regression(winner: &Fitness, loser: &Fitness) -> Self {
        if winner.el && !loser.el {
            Self::RegressionEl
        } else if winner.a > loser.a {
            Self::RegressionA
        } else if winner.w > loser.w {
            Self::RegressionW
        } else {
            Self::RegressionEf
        }
    }
}

/// Deterministic D1-GUARD / fossil rejection record persisted in `guard_rejects.jsonl` (`Plan 035` MC-B2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardReject {
    pub h: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub reason: RejectReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub rejected_diff: String,
}

/// Summary returned by [`Store::verify_lineage_integrity`] (`Plan 035` MC-B2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageIntegrity {
    pub living: usize,
    pub fossils: usize,
    pub archive_elites: usize,
    pub verified_links: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fossil {
    pub v: Variant,
    /// Hash of the variant that displaced it.
    pub by: String,
    pub f: Option<Fitness>,
    /// Paired regressions (`mode:case`) where the loser passed and the winner failed (`DH-02`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reg: Vec<String>,
}

/// Lineage, runs and fossils live outside Git. Every line passes the guard before it touches disk.
pub struct Store {
    root: PathBuf,
    cap: usize,
}

fn io(error: impl ToString) -> Fault {
    Fault::new(Code::Io, error.to_string())
}

impl Store {
    pub fn open(root: &Path, cap: usize) -> Res<Self> {
        fs::create_dir_all(root).map_err(io)?;
        Ok(Self {
            root: root.to_path_buf(),
            cap: cap.max(1),
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Res<Vec<T>> {
        let path = self.path(name);
        if !path.exists() {
            return Ok(Vec::new());
        }
        fs::read_to_string(&path)
            .map_err(io)?
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).map_err(io))
            .collect()
    }

    /// Writes `items` atomically via a writer-unique temp file + `sync_all()` + `rename` + Unix dir fsync.
    /// Must only be called while holding [`with_dir_lock`] on `self.root` (`Plan 038` T1).
    fn write_unlocked<T: Serialize>(&self, name: &str, items: &[T]) -> Res<()> {
        let mut text = String::new();
        for item in items {
            let line = serde_json::to_string(item).map_err(io)?;
            let raw = line.replace("\\\\", "\\");
            if parlamento_guard::contains_secret_content(&raw)
                || parlamento_guard::contains_personal(&raw)
                || crate::budget::contains_api_key_pattern(&raw)
            {
                return Err(Fault::new(Code::Leak, json!({ "file": name })));
            }
            text.push_str(&line);
            text.push('\n');
        }
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp = self.path(&format!("{name}.{}.{seq}.{nanos}.tmp", std::process::id()));
        {
            let mut file = File::create(&temp).map_err(io)?;
            file.write_all(text.as_bytes()).map_err(io)?;
            file.sync_all().map_err(io)?;
        }
        fs::rename(&temp, self.path(name)).map_err(io)?;
        #[cfg(unix)]
        if let Ok(dir_file) = File::open(&self.root) {
            let _ = dir_file.sync_all();
        }
        self.cleanup_orphan_temps_unlocked();
        Ok(())
    }

    /// Removes orphaned `*.tmp` files left by crashed writers. Safe because caller holds `with_dir_lock`.
    fn cleanup_orphan_temps_unlocked(&self) {
        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("tmp") {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    pub fn living(&self) -> Res<Vec<Variant>> {
        self.read("lineage.jsonl")
    }

    pub fn fossils(&self) -> Res<Vec<Fossil>> {
        self.read("fossils.jsonl")
    }

    /// Set of extinct genome hashes recorded in `fossils.jsonl` (`DH-01`).
    pub fn fossil_hashes(&self) -> Res<BTreeSet<String>> {
        Ok(self.fossils()?.into_iter().map(|f| f.v.h).collect())
    }

    pub fn find(&self, h: &str) -> Res<Option<Variant>> {
        if let Some(found) = self.living()?.into_iter().find(|v| v.h == h) {
            return Ok(Some(found));
        }
        Ok(self.fossils()?.into_iter().map(|f| f.v).find(|v| v.h == h))
    }

    /// Idempotent: a hash already alive is not born twice. Refuses to resurrect extinct fossils (`DH-01`).
    pub fn born(&self, variants: &[Variant]) -> Res<()> {
        with_dir_lock(&self.root, || {
            let extinct = self.fossil_hashes()?;
            for variant in variants {
                if extinct.contains(&variant.h) {
                    return Err(Fault::new(
                        Code::Viable,
                        json!({ "h": variant.h, "reason": "fossil_resurrection" }),
                    ));
                }
            }
            let mut living = self.living()?;
            for variant in variants {
                if !living.iter().any(|v| v.h == variant.h) {
                    living.push(variant.clone());
                }
            }
            self.write_unlocked("lineage.jsonl", &living)
        })
    }

    pub fn runs(&self, h: &str) -> Res<Vec<Run>> {
        Ok(self
            .read::<Run>("runs.jsonl")?
            .into_iter()
            .filter(|run| run.h == h)
            .collect())
    }

    pub fn all_runs(&self) -> Res<Vec<Run>> {
        self.read("runs.jsonl")
    }

    /// Persists runs under exclusive lock (`Plan 038` T1+T2):
    /// - When `run_id` is `Some`, deduplicates by `run_id`.
    /// - When `run_id` is `None`, deduplicates by `(h, m, case, rep)` so distinct repetitions coexist
    ///   while preserving exact backward compatibility for legacy `rep = 0` runs.
    ///
    /// Fails closed with `E_LEAK` on any adversarial or synthetic case (`Plan 044` AW-00): this is the
    /// only writer of `runs.jsonl`, so the main fitness, gates and promotion never read one.
    pub fn record(&self, runs: &[Run]) -> Res<()> {
        reject_adversarial_runs(runs)?;
        with_dir_lock(&self.root, || {
            let mut all: Vec<Run> = self.read("runs.jsonl")?;
            all.retain(|old| {
                !runs.iter().any(|new| match (&new.run_id, &old.run_id) {
                    (Some(nid), Some(oid)) => nid == oid,
                    (Some(_), None) => false,
                    (None, _) => {
                        new.h == old.h
                            && new.m == old.m
                            && new.case == old.case
                            && new.rep == old.rep
                    }
                })
            });
            all.extend_from_slice(runs);
            self.write_unlocked("runs.jsonl", &all)
        })
    }

    /// Moves the loser from the lineage to the fossil record and prunes the oldest fossils over the cap.
    pub fn extinct(&self, loser: &str, winner: &str, fitness: Option<Fitness>) -> Res<()> {
        self.extinct_with_reg(loser, winner, fitness, Vec::new())
    }

    /// Moves the loser to the fossil record along with paired regressions (`DH-02`) under one exclusive lock.
    pub fn extinct_with_reg(
        &self,
        loser: &str,
        winner: &str,
        fitness: Option<Fitness>,
        reg: Vec<String>,
    ) -> Res<()> {
        with_dir_lock(&self.root, || {
            let mut living = self.living()?;
            let Some(index) = living.iter().position(|v| v.h == loser) else {
                return Ok(());
            };
            let variant = living.remove(index);
            let mut fossils = self.fossils()?;
            fossils.push(Fossil {
                v: variant,
                by: winner.to_string(),
                f: fitness,
                reg,
            });
            let excess = fossils.len().saturating_sub(self.cap);
            fossils.drain(..excess);
            self.write_unlocked("fossils.jsonl", &fossils)?;
            self.write_unlocked("lineage.jsonl", &living)
        })
    }

    pub fn load_archive(&self) -> Res<MapElitesArchive> {
        let items: Vec<Elite> = self.read("archive.jsonl")?;
        let mut archive = MapElitesArchive::new();
        for elite in items {
            match elite.mode {
                Mode::Replay => {
                    archive.replay.insert(elite.cell, elite);
                }
                Mode::Behavioral => {
                    archive.behavioral.insert(elite.cell, elite);
                }
            }
        }
        Ok(archive)
    }

    pub fn save_archive(&self, archive: &MapElitesArchive) -> Res<()> {
        with_dir_lock(&self.root, || {
            let mut items: Vec<Elite> = archive.replay.values().cloned().collect();
            items.extend(archive.behavioral.values().cloned());
            self.write_unlocked("archive.jsonl", &items)
        })
    }

    /// Reads deterministic guard/fossil rejection telemetry from `guard_rejects.jsonl` (`MC-B2`).
    pub fn guard_rejects(&self) -> Res<Vec<GuardReject>> {
        self.read(GUARD_REJECTS_FILE)
    }

    /// Persists one rejection record into `guard_rejects.jsonl` after passing `parlamento-guard` (`MC-B2`).
    pub fn record_guard_reject(&self, reject: GuardReject) -> Res<()> {
        self.record_guard_rejects(&[reject])
    }

    /// Persists a batch of rejection records into `guard_rejects.jsonl` (`MC-B2`).
    pub fn record_guard_rejects(&self, rejects: &[GuardReject]) -> Res<()> {
        if rejects.is_empty() {
            return Ok(());
        }
        with_dir_lock(&self.root, || {
            let mut all = self.guard_rejects()?;
            all.extend_from_slice(rejects);
            self.write_unlocked(GUARD_REJECTS_FILE, &all)
        })
    }

    /// Reads generation history persisted for the anti-Goodhart circuit breaker (`Plan 038` T5).
    pub fn generations(&self) -> Res<Vec<GenerationScore>> {
        self.read(GENERATIONS_FILE)
    }

    /// Appends one `GenerationScore` to `generations.jsonl` atomically under exclusive lock (`Plan 038` T5).
    pub fn record_generation(&self, score: GenerationScore) -> Res<()> {
        with_dir_lock(&self.root, || {
            let mut all = self.generations()?;
            all.push(score);
            self.write_unlocked(GENERATIONS_FILE, &all)
        })
    }

    /// Verifies lineage `parent_id` integrity across `lineage.jsonl`, `fossils.jsonl`, and `archive.jsonl` (`MC-B2`).
    /// Fails with `Code::Hash` if any `g > 0` variant has no parent, if any `parent_id` is dangling,
    /// or if an archived elite's `parent_id` disagrees with its stored variant.
    pub fn verify_lineage_integrity(&self) -> Res<LineageIntegrity> {
        let living = self.living()?;
        let fossils = self.fossils()?;
        let archive = self.load_archive()?;

        let mut known: BTreeSet<&str> = BTreeSet::new();
        let mut expected_parent: std::collections::BTreeMap<&str, Option<&str>> =
            std::collections::BTreeMap::new();
        for v in &living {
            known.insert(v.h.as_str());
            expected_parent.insert(v.h.as_str(), v.p.first().map(String::as_str));
        }
        for f in &fossils {
            known.insert(f.v.h.as_str());
            expected_parent.insert(f.v.h.as_str(), f.v.p.first().map(String::as_str));
        }

        let mut verified_links = 0usize;
        for v in living.iter().chain(fossils.iter().map(|f| &f.v)) {
            if v.g > 0 && v.p.is_empty() {
                return Err(Fault::new(
                    Code::Hash,
                    json!({ "h": v.h, "g": v.g, "reason": "missing_parent_id" }),
                ));
            }
            for pid in &v.p {
                if !known.contains(pid.as_str()) {
                    return Err(Fault::new(
                        Code::Hash,
                        json!({ "h": v.h, "parent_id": pid, "reason": "dangling_parent_id" }),
                    ));
                }
                verified_links += 1;
            }
        }

        let elites: Vec<&Elite> = archive
            .replay
            .values()
            .chain(archive.behavioral.values())
            .collect();
        for elite in &elites {
            if let Some(pid) = elite.parent_id.as_deref() {
                if !known.contains(pid) {
                    return Err(Fault::new(
                        Code::Hash,
                        json!({
                            "h": elite.h,
                            "parent_id": pid,
                            "reason": "dangling_archive_parent_id"
                        }),
                    ));
                }
                if let Some(Some(exp)) = expected_parent.get(elite.h.as_str()) {
                    if *exp != pid {
                        return Err(Fault::new(
                            Code::Hash,
                            json!({
                                "h": elite.h,
                                "parent_id": pid,
                                "expected_parent_id": exp,
                                "reason": "mismatched_archive_parent_id"
                            }),
                        ));
                    }
                }
                verified_links += 1;
            } else if let Some(Some(exp)) = expected_parent.get(elite.h.as_str()) {
                return Err(Fault::new(
                    Code::Hash,
                    json!({
                        "h": elite.h,
                        "expected_parent_id": exp,
                        "reason": "missing_archive_parent_id"
                    }),
                ));
            }
        }

        Ok(LineageIntegrity {
            living: living.len(),
            fossils: fossils.len(),
            archive_elites: elites.len(),
            verified_links,
        })
    }

    /// Reads all runs and applies the unified Dev behavioral boundary (`Plan 047` DN-00).
    pub fn dev_behavioral_runs(&self, sealed: &BTreeSet<String>) -> Res<Vec<Run>> {
        dev_behavioral_runs(&self.all_runs()?, sealed)
    }
}

/// Unified Dev behavioral run boundary (`Plan 047` DN-00):
/// - Fails closed with `Code::Leak` if any adversarial case ID (`adv-*`, `synthetic:*`) is present.
/// - Silently filters to `Mode::Behavioral`, `beh-dev-*` prefix, and `!sealed.contains(case)`.
pub fn dev_behavioral_runs(runs: &[Run], sealed: &BTreeSet<String>) -> Res<Vec<Run>> {
    reject_adversarial_runs(runs)?;
    Ok(runs
        .iter()
        .filter(|r| {
            r.m == Mode::Behavioral
                && r.case.starts_with("beh-dev-")
                && !sealed.contains(&r.case)
        })
        .cloned()
        .collect())
}

/// Strict Dev behavioral run boundary (`Plan 047` DN-00):
/// fails closed with `Code::Leak` on both adversarial IDs and any `sealed` case present in `runs`.
pub fn dev_behavioral_runs_strict(runs: &[Run], sealed: &BTreeSet<String>) -> Res<Vec<Run>> {
    reject_adversarial_runs(runs)?;
    if let Some(leaked) = runs.iter().find(|r| sealed.contains(&r.case)) {
        return Err(Fault::new(
            Code::Leak,
            json!({ "case": leaked.case, "reason": "sealed_case" }),
        ));
    }
    Ok(runs
        .iter()
        .filter(|r| r.m == Mode::Behavioral && r.case.starts_with("beh-dev-"))
        .cloned()
        .collect())
}
