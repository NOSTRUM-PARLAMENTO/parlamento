//! `Plan 050` El Trinquete: cumulative culture across Darwin islands.
//!
//! Islands already trade genomes (`islands.rs`). Group-Evolving Agents and SAGE found that sharing
//! *distilled* experience beats sharing raw logs, and the ratchet of human culture is that what one
//! generation learns is not lost by the next. Here each island distills, from its own lineage and
//! paired dev runs, which mutation mechanism moved the `ok` rate and by how much; the shared culture
//! pools those effects with shrinkage; `propose` with `ranker: "ratchet"` orders children by them.
//! Selection stays empirical: culture only chooses which children get evaluated.
//!
//! The ratchet: an island's entry is replaced only by a distillation with at least as many paired
//! observations, so evidence never shrinks. Keys name only skills, chambers and loci — never a
//! genome hash, case id, repo or path. 0 tokens.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::fitness::Run;
use crate::mutate::{Op, Variant};
use crate::store::dev_behavioral_runs;
use crate::{Code, Fault, Res};

/// Pseudo-observations that pull a mechanism's mean effect towards 0.
pub const SHRINK: f64 = 3.0;
/// Culture file format version.
pub const VERSION: u32 = 1;
/// Maximum length of an island label.
pub const MAX_LABEL: usize = 32;

/// Observed effect of one mechanism: paired `ok`-rate deltas, child minus parent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub n: u32,
    pub sum: f64,
    pub wins: u32,
    pub losses: u32,
}

impl Effect {
    fn add(&mut self, delta: f64) {
        self.n += 1;
        self.sum += delta;
        self.wins += u32::from(delta > 0.0);
        self.losses += u32::from(delta < 0.0);
    }

    fn merge(&mut self, other: &Effect) {
        self.n += other.n;
        self.sum += other.sum;
        self.wins += other.wins;
        self.losses += other.losses;
    }

    /// Mean delta shrunk towards 0 by [`SHRINK`] pseudo-observations.
    pub fn shrunk(&self) -> f64 {
        self.sum / (f64::from(self.n) + SHRINK)
    }
}

/// What one island has learned.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Lessons {
    /// Paired observations behind `effects` (the ratchet compares this).
    pub obs: u32,
    pub effects: BTreeMap<String, Effect>,
}

/// Shared culture: one entry per island.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Culture {
    pub v: u32,
    pub islands: BTreeMap<String, Lessons>,
}

impl Default for Culture {
    fn default() -> Self {
        Self {
            v: VERSION,
            islands: BTreeMap::new(),
        }
    }
}

/// Mechanism key of `child`'s single operator, or `None` for genesis or several operators.
/// A flip records its direction (`+` expresses the skill, `-` removes it); a swap its sorted loci.
pub fn mechanism(child: &Variant) -> Option<String> {
    let [op] = child.o.as_slice() else {
        return None;
    };
    Some(match op {
        Op::Flip { s, c } => {
            let on = child.z.expr.get(s).is_some_and(|set| set.contains(c));
            format!("flip{}:{s}@{c}", if on { '+' } else { '-' })
        }
        Op::Swap { a, b } => {
            let (x, y) = if a <= b { (a, b) } else { (b, a) };
            format!("swap:{x}|{y}")
        }
        Op::Cross { .. } => "cross".to_string(),
    })
}

fn ok_rates(runs: &[Run]) -> BTreeMap<(&str, &str), (u32, u32)> {
    let mut out: BTreeMap<(&str, &str), (u32, u32)> = BTreeMap::new();
    for r in runs {
        let cell = out.entry((r.h.as_str(), r.case.as_str())).or_default();
        cell.0 += u32::from(r.ok);
        cell.1 += 1;
    }
    out
}

/// Distills an island: for every variant with one parent and one operator, the mean over shared dev
/// cases of `ok(child) - ok(parent)`. Sealed cases are dropped and an adversarial case is `E_LEAK`,
/// through the same frontier as every other Dev reader (`store::dev_behavioral_runs`).
pub fn distill(variants: &[Variant], runs: &[Run], sealed: &BTreeSet<String>) -> Res<Lessons> {
    let dev = dev_behavioral_runs(runs, sealed)?;
    let rates = ok_rates(&dev);
    let mut cases_of: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (h, case) in rates.keys() {
        cases_of.entry(h).or_default().insert(case);
    }
    let mut out = Lessons::default();
    for child in variants {
        let (Some(key), [parent]) = (mechanism(child), child.p.as_slice()) else {
            continue;
        };
        let (Some(mine), Some(theirs)) = (cases_of.get(child.h.as_str()), cases_of.get(parent.as_str()))
        else {
            continue;
        };
        let shared: Vec<&&str> = mine.intersection(theirs).collect();
        if shared.is_empty() {
            continue;
        }
        let rate = |h: &str, case: &str| {
            let (ok, n) = rates[&(h, case)];
            f64::from(ok) / f64::from(n.max(1))
        };
        let delta = shared
            .iter()
            .map(|case| rate(&child.h, case) - rate(parent, case))
            .sum::<f64>()
            / shared.len() as f64;
        out.effects.entry(key).or_default().add(delta);
        out.obs += 1;
    }
    Ok(out)
}

/// A label safe to share: lowercase `[a-z0-9_-]`, at most [`MAX_LABEL`] characters.
pub fn label(raw: &str) -> Res<String> {
    let l = raw.trim().to_ascii_lowercase();
    let ok = !l.is_empty()
        && l.len() <= MAX_LABEL
        && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err(Fault::new(Code::Input, json!({ "at": "ratchet.label" })));
    }
    Ok(l)
}

impl Culture {
    pub fn load(path: &Path) -> Res<Self> {
        let Ok(text) = fs::read_to_string(path) else {
            return Ok(Self::default());
        };
        let culture: Culture = serde_json::from_str(&text)
            .map_err(|_| Fault::new(Code::Io, json!({ "at": "ratchet.load" })))?;
        if culture.v != VERSION {
            return Err(Fault::new(Code::Input, json!({ "at": "ratchet.version", "v": culture.v })));
        }
        Ok(culture)
    }

    /// Writes atomically after the same leak checks as every Darwin store line.
    pub fn save(&self, path: &Path) -> Res<()> {
        let text = serde_json::to_string_pretty(self).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&text)
            || parlamento_guard::contains_personal(&text)
            || crate::budget::contains_api_key_pattern(&text)
        {
            return Err(Fault::new(Code::Leak, json!({ "at": "ratchet.save" })));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        fs::rename(&tmp, path).map_err(|e| Fault::new(Code::Io, e.to_string()))
    }

    /// Stores `lessons` for `island` unless the stored entry has more observations. Returns whether
    /// the entry changed.
    pub fn absorb(&mut self, island: &str, lessons: Lessons) -> Res<bool> {
        let island = label(island)?;
        if self
            .islands
            .get(&island)
            .is_some_and(|old| old.obs > lessons.obs || *old == lessons)
        {
            return Ok(false);
        }
        self.islands.insert(island, lessons);
        Ok(true)
    }

    /// Every island's effects pooled per mechanism, optionally leaving one island out.
    pub fn pooled(&self, except: Option<&str>) -> BTreeMap<String, Effect> {
        let mut out: BTreeMap<String, Effect> = BTreeMap::new();
        for (island, lessons) in &self.islands {
            if except == Some(island.as_str()) {
                continue;
            }
            for (key, e) in &lessons.effects {
                out.entry(key.clone()).or_default().merge(e);
            }
        }
        out
    }

    /// Cultural prior of a child: the shrunk pooled effect of its mechanism (0 if unknown).
    pub fn prior(pooled: &BTreeMap<String, Effect>, child: &Variant) -> f64 {
        mechanism(child)
            .and_then(|k| pooled.get(&k))
            .map_or(0.0, Effect::shrunk)
    }
}
