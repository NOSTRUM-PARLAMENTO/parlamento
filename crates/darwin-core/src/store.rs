use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::archive::{Elite, MapElitesArchive};
use crate::budget::Mode;
use crate::fitness::{Fitness, Run};
use crate::mutate::Variant;
use crate::{Code, Fault, Res};

pub const DEFAULT_FOSSIL_CAP: usize = 256;
pub const GUARD_REJECTS_FILE: &str = "guard_rejects.jsonl";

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

    fn write<T: Serialize>(&self, name: &str, items: &[T]) -> Res<()> {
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
        let temp = self.path(&format!("{name}.tmp"));
        fs::write(&temp, text).map_err(io)?;
        fs::rename(&temp, self.path(name)).map_err(io)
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
        self.write("lineage.jsonl", &living)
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

    /// A rerun of the same (variant, mode, case) replaces the previous record.
    pub fn record(&self, runs: &[Run]) -> Res<()> {
        let mut all: Vec<Run> = self.read("runs.jsonl")?;
        all.retain(|old| {
            !runs
                .iter()
                .any(|new| new.h == old.h && new.m == old.m && new.case == old.case)
        });
        all.extend_from_slice(runs);
        self.write("runs.jsonl", &all)
    }

    /// Moves the loser from the lineage to the fossil record and prunes the oldest fossils over the cap.
    pub fn extinct(&self, loser: &str, winner: &str, fitness: Option<Fitness>) -> Res<()> {
        self.extinct_with_reg(loser, winner, fitness, Vec::new())
    }

    /// Moves the loser to the fossil record along with paired regressions (`DH-02`).
    pub fn extinct_with_reg(
        &self,
        loser: &str,
        winner: &str,
        fitness: Option<Fitness>,
        reg: Vec<String>,
    ) -> Res<()> {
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
        self.write("fossils.jsonl", &fossils)?;
        self.write("lineage.jsonl", &living)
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
        let mut items: Vec<Elite> = archive.replay.values().cloned().collect();
        items.extend(archive.behavioral.values().cloned());
        self.write("archive.jsonl", &items)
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
        let mut all = self.guard_rejects()?;
        all.extend_from_slice(rejects);
        self.write(GUARD_REJECTS_FILE, &all)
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
}
