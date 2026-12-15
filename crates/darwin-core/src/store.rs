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
}
