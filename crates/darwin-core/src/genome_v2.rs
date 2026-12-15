use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::genome::{Genome, Niche, Seat, LOCI};
use crate::guard::Breach;
use crate::mutate::Rng;
use crate::{Code, Fault, Res};

/// Hard lower bound on exploration rate: Darwin can never collapse to greedy exploitation.
pub const MIN_EPSILON: f64 = 0.15;
pub const MAX_EPSILON: f64 = 0.50;
pub const MIN_ROUNDS: u8 = 1;
pub const MAX_ROUNDS: u8 = 3;
pub const MIN_RUBRIC_WEIGHT: u8 = 10;
pub const MAX_RUBRIC_WEIGHT: u8 = 50;
pub const RUBRIC_SUM: u8 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebateFormat {
    RedTeam,
    Dialectic,
    LincolnDouglas,
    BritishParliamentary,
}

impl DebateFormat {
    pub const ALL: [DebateFormat; 4] = [
        Self::RedTeam,
        Self::Dialectic,
        Self::LincolnDouglas,
        Self::BritishParliamentary,
    ];

    pub fn rigor_level(self) -> u8 {
        match self {
            Self::RedTeam => 0,
            Self::Dialectic | Self::LincolnDouglas => 1,
            Self::BritishParliamentary => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CritiqueMode {
    Standard,
    Premortem,
    DeletionTest,
    Steelman,
}

impl CritiqueMode {
    pub const ALL: [CritiqueMode; 4] = [
        Self::Standard,
        Self::Premortem,
        Self::DeletionTest,
        Self::Steelman,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RubricWeights {
    #[serde(rename = "ev")]
    pub evidence: u8,
    #[serde(rename = "fe")]
    pub feasibility: u8,
    #[serde(rename = "rk")]
    pub risk: u8,
    #[serde(rename = "rv")]
    pub reversibility: u8,
}

impl Default for RubricWeights {
    fn default() -> Self {
        Self {
            evidence: 25,
            feasibility: 25,
            risk: 25,
            reversibility: 25,
        }
    }
}

impl RubricWeights {
    pub fn is_valid(&self) -> bool {
        let vals = [self.evidence, self.feasibility, self.risk, self.reversibility];
        let sum: u16 = vals.iter().map(|&v| v as u16).sum();
        sum == RUBRIC_SUM as u16
            && vals
                .iter()
                .all(|&v| (MIN_RUBRIC_WEIGHT..=MAX_RUBRIC_WEIGHT).contains(&v))
    }

    pub fn as_array(&self) -> [u8; 4] {
        [self.evidence, self.feasibility, self.risk, self.reversibility]
    }

    pub fn from_array(a: [u8; 4]) -> Self {
        Self {
            evidence: a[0],
            feasibility: a[1],
            risk: a[2],
            reversibility: a[3],
        }
    }

    /// 0 = speed/feasibility-leaning, 1 = balanced, 2 = risk/reversibility-strict.
    pub fn posture_bin(&self) -> u8 {
        let caution = self.risk as u16 + self.reversibility as u16;
        if caution >= 55 {
            2
        } else if caution <= 45 {
            0
        } else {
            1
        }
    }
}

/// Declarative mutable protocol for Logic Colosseum inside the Senate.
/// Pure inert parameters — never mutates `parlamento-guard` or `.parlamento/rules.wasm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColosseumGenome {
    #[serde(rename = "fm")]
    pub format: DebateFormat,
    #[serde(rename = "rd")]
    pub rounds: u8,
    #[serde(rename = "rb")]
    pub rubric: RubricWeights,
    #[serde(rename = "cr")]
    pub critique: CritiqueMode,
    #[serde(rename = "bj")]
    pub blind_judge: bool,
    #[serde(rename = "jm")]
    pub judge_margin_flip: u8,
}

impl Default for ColosseumGenome {
    fn default() -> Self {
        Self {
            format: DebateFormat::Dialectic,
            rounds: 2,
            rubric: RubricWeights::default(),
            critique: CritiqueMode::Standard,
            blind_judge: true,
            judge_margin_flip: 2,
        }
    }
}

impl ColosseumGenome {
    pub fn is_valid(&self) -> bool {
        (MIN_ROUNDS..=MAX_ROUNDS).contains(&self.rounds)
            && self.rubric.is_valid()
            && (1..=4).contains(&self.judge_margin_flip)
    }

    pub fn mutate_point(&self, rng: &mut Rng) -> Option<(Self, ColosseumOp)> {
        let mut next = self.clone();
        match rng.below(5) {
            0 => {
                let candidate = DebateFormat::ALL[rng.below(DebateFormat::ALL.len())];
                if candidate == next.format {
                    return None;
                }
                next.format = candidate;
                Some((next, ColosseumOp::Format { to: candidate }))
            }
            1 => {
                let candidate = MIN_ROUNDS + rng.below((MAX_ROUNDS - MIN_ROUNDS + 1) as usize) as u8;
                if candidate == next.rounds {
                    return None;
                }
                next.rounds = candidate;
                Some((next, ColosseumOp::Rounds { to: candidate }))
            }
            2 => {
                let from = rng.below(4);
                let to = rng.below(4);
                if from == to {
                    return None;
                }
                let mut arr = next.rubric.as_array();
                let delta: u8 = 5;
                if arr[from] < MIN_RUBRIC_WEIGHT + delta || arr[to] + delta > MAX_RUBRIC_WEIGHT {
                    return None;
                }
                arr[from] -= delta;
                arr[to] += delta;
                next.rubric = RubricWeights::from_array(arr);
                Some((
                    next,
                    ColosseumOp::Rubric {
                        from: from as u8,
                        to: to as u8,
                        delta,
                    },
                ))
            }
            3 => {
                let candidate = CritiqueMode::ALL[rng.below(CritiqueMode::ALL.len())];
                if candidate == next.critique {
                    return None;
                }
                next.critique = candidate;
                Some((next, ColosseumOp::Critique { to: candidate }))
            }
            _ => {
                let to = !next.blind_judge;
                next.blind_judge = to;
                Some((next, ColosseumOp::BlindJudge { to }))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum ColosseumOp {
    #[serde(rename = "col_fmt")]
    Format { to: DebateFormat },
    #[serde(rename = "col_rd")]
    Rounds { to: u8 },
    #[serde(rename = "col_rb")]
    Rubric { from: u8, to: u8, delta: u8 },
    #[serde(rename = "col_cr")]
    Critique { to: CritiqueMode },
    #[serde(rename = "col_bj")]
    BlindJudge { to: bool },
}

/// Self-modifying search parameters (hyper-evolution locus) with hard floor `epsilon >= 0.15`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MetaLocus {
    /// Exploration probability (choosing a random occupied MAP-Elites cell). Hard floor >= 0.15.
    #[serde(rename = "ep")]
    pub epsilon: f64,
    /// Probability of crossover when a mate is available (`0.10..=0.60`).
    #[serde(rename = "xr")]
    pub cross_rate: f64,
    /// Probability of mutating `ColosseumGenome` vs. seats/skills (`0.20..=0.80`).
    #[serde(rename = "cr")]
    pub colosseum_rate: f64,
    /// Number of point mutations per offspring (`1..=2`).
    #[serde(rename = "st")]
    pub step_scale: u8,
}

impl Default for MetaLocus {
    fn default() -> Self {
        Self {
            epsilon: 0.25,
            cross_rate: 0.30,
            colosseum_rate: 0.50,
            step_scale: 1,
        }
    }
}

impl MetaLocus {
    pub fn is_valid(&self) -> bool {
        self.epsilon.is_finite()
            && self.cross_rate.is_finite()
            && self.colosseum_rate.is_finite()
            && (MIN_EPSILON..=MAX_EPSILON).contains(&self.epsilon)
            && (0.10..=0.60).contains(&self.cross_rate)
            && (0.20..=0.80).contains(&self.colosseum_rate)
            && (1..=2).contains(&self.step_scale)
    }

    pub fn clamped(mut self) -> Self {
        self.epsilon = self.epsilon.clamp(MIN_EPSILON, MAX_EPSILON);
        self.cross_rate = self.cross_rate.clamp(0.10, 0.60);
        self.colosseum_rate = self.colosseum_rate.clamp(0.20, 0.80);
        self.step_scale = self.step_scale.clamp(1, 2);
        self
    }

    pub fn mutate(&self, rng: &mut Rng) -> Self {
        let mut next = *self;
        let dir = if rng.below(2) == 0 { -0.05 } else { 0.05 };
        match rng.below(4) {
            0 => next.epsilon = round2(next.epsilon + dir),
            1 => next.cross_rate = round2(next.cross_rate + dir),
            2 => next.colosseum_rate = round2(next.colosseum_rate + dir),
            _ => next.step_scale = if next.step_scale == 1 { 2 } else { 1 },
        }
        next.clamped()
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// AgentGenome v2: unified, agent-agnostic genotype combining chamber/slot routing,
/// skill expression, optional `ColosseumGenome`, and optional `MetaLocus`.
///
/// Backward-compatibility invariant: when `colosseum` and `meta` are `None`,
/// serialization emits `{ "s": ..., "x": ... }` byte-for-byte identical to v1 `Genome`,
/// preserving the exact Gen 0 SHA-256 hash (`4b25d64b...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentGenome {
    #[serde(rename = "s")]
    pub seats: BTreeMap<String, Seat>,
    #[serde(rename = "x")]
    pub expr: BTreeMap<String, BTreeSet<String>>,
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    pub colosseum: Option<ColosseumGenome>,
    #[serde(rename = "m", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<MetaLocus>,
}

impl AgentGenome {
    pub fn from_v1(v1: Genome) -> Self {
        Self {
            seats: v1.seats,
            expr: v1.expr,
            colosseum: None,
            meta: None,
        }
    }

    pub fn to_v1(&self) -> Genome {
        Genome {
            seats: self.seats.clone(),
            expr: self.expr.clone(),
        }
    }

    pub fn hash(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn is_valid(&self) -> bool {
        let col_ok = self.colosseum.as_ref().is_none_or(ColosseumGenome::is_valid);
        let meta_ok = self.meta.as_ref().is_none_or(MetaLocus::is_valid);
        col_ok && meta_ok
    }

    /// Deterministic mutation across seats, skills, `ColosseumGenome`, and `MetaLocus`.
    pub fn mutate_v2(&self, niche: &Niche, rng: &mut Rng) -> Option<Self> {
        let meta = self.meta.unwrap_or_default().clamped();
        let steps = meta.step_scale as usize;
        let mut child = self.clone();
        let mut changed = false;

        for _ in 0..steps {
            let roll = (rng.below(100) as f64) / 100.0;
            if roll < meta.colosseum_rate {
                let base_col = child.colosseum.clone().unwrap_or_default();
                if let Some((next_col, _)) = base_col.mutate_point(rng) {
                    child.colosseum = Some(next_col);
                    changed = true;
                    continue;
                }
            }
            // Small chance (15%) to evolve MetaLocus itself while enforcing epsilon >= 0.15.
            if rng.below(100) < 15 {
                let next_meta = meta.mutate(rng);
                if child.meta != Some(next_meta) {
                    child.meta = Some(next_meta);
                    changed = true;
                    continue;
                }
            }
            // Otherwise mutate skill expression or swap seats.
            let flips: Vec<(&String, &String)> = niche
                .roles
                .iter()
                .flat_map(|(skill, roles)| roles.iter().map(move |chamber| (skill, chamber)))
                .collect();
            if !flips.is_empty() && rng.below(2) == 0 {
                let (skill, chamber) = flips[rng.below(flips.len())];
                let set = child.expr.entry(skill.clone()).or_default();
                if !set.remove(chamber) {
                    set.insert(chamber.clone());
                }
                changed = true;
            } else {
                let keys: Vec<String> = child.seats.keys().cloned().collect();
                if keys.len() >= 2 {
                    let a = &keys[rng.below(keys.len())];
                    let b = &keys[rng.below(keys.len())];
                    if a != b {
                        let seat_a = child.seats.get(a)?.clone();
                        let seat_b = child.seats.insert(b.clone(), seat_a)?;
                        child.seats.insert(a.clone(), seat_b);
                        changed = true;
                    }
                }
            }
        }

        if changed && child.is_valid() && child.hash() != self.hash() {
            Some(child)
        } else {
            None
        }
    }

    pub fn cross_v2(&self, other: &Self, rng: &mut Rng) -> Option<Self> {
        let mut child = self.clone();
        for (locus, seat) in &other.seats {
            if rng.below(2) == 1 {
                child.seats.insert(locus.clone(), seat.clone());
            }
        }
        for (skill, set) in &other.expr {
            if rng.below(2) == 1 {
                child.expr.insert(skill.clone(), set.clone());
            }
        }
        if rng.below(2) == 1 && other.colosseum.is_some() {
            child.colosseum = other.colosseum.clone();
        }
        if rng.below(2) == 1 && other.meta.is_some() {
            child.meta = other.meta.map(MetaLocus::clamped);
        }
        let h = child.hash();
        if child.is_valid() && h != self.hash() && h != other.hash() {
            Some(child)
        } else {
            None
        }
    }
}

/// Agent-agnostic adapter contract (`Plan 013` D13-03/D13-03b + `Plan 016` P16-08).
pub trait GenomeAdapter {
    fn agent_id(&self) -> &'static str;
    fn allowlist(&self) -> &'static [&'static str];
    fn immutable(&self) -> &'static [&'static str];
    fn read(&self, source: &Value) -> Res<(AgentGenome, Niche)>;
    fn express(&self, genome: &AgentGenome, base: &Value) -> Res<Value>;
    fn validate(&self, genome: &AgentGenome, base: &Value) -> bool;
    fn check_phenotype(&self, base: &Value, candidate: &Value) -> Vec<Breach>;
}

/// Parlamento adapter over `agents/parlamento/baml_src/catalog.json`.
pub struct ParlamentoAdapter;

impl GenomeAdapter for ParlamentoAdapter {
    fn agent_id(&self) -> &'static str {
        "parlamento"
    }

    fn allowlist(&self) -> &'static [&'static str] {
        crate::guard::ALLOW
    }

    fn immutable(&self) -> &'static [&'static str] {
        crate::guard::IMMUTABLE
    }

    fn read(&self, catalog: &Value) -> Res<(AgentGenome, Niche)> {
        let (v1, niche) = Genome::read(catalog)?;
        let colosseum = match catalog.get("colosseum") {
            None | Some(Value::Null) => None,
            Some(raw) => {
                let parsed: ColosseumGenome = serde_json::from_value(raw.clone())
                    .map_err(|_| Fault::new(Code::Genome, json!({ "at": "colosseum" })))?;
                if !parsed.is_valid() {
                    return Err(Fault::new(Code::Slot, json!({ "at": "colosseum" })));
                }
                Some(parsed)
            }
        };
        let mut genome = AgentGenome::from_v1(v1);
        genome.colosseum = colosseum;
        Ok((genome, niche))
    }

    fn express(&self, genome: &AgentGenome, base: &Value) -> Res<Value> {
        if !genome.is_valid() {
            return Err(Fault::new(Code::Slot, json!({ "at": "agent_genome_v2" })));
        }
        let mut out = genome.to_v1().express(base)?;
        if let Some(col) = &genome.colosseum {
            if let Some(obj) = out.as_object_mut() {
                obj.insert(
                    "colosseum".to_string(),
                    serde_json::to_value(col)
                        .map_err(|_| Fault::new(Code::Genome, json!({ "at": "colosseum" })))?,
                );
            }
        }
        Ok(out)
    }

    fn validate(&self, genome: &AgentGenome, base: &Value) -> bool {
        if !genome.is_valid() {
            return false;
        }
        // Parlamento chamber invariants: all 4 LOCI present, distinct families in lower_house vs senate,
        // president does not share model with lower_house or senate.
        if !LOCI.iter().all(|l| genome.seats.contains_key(*l)) {
            return false;
        }
        let lh = &genome.seats["lower_house"];
        let sen = &genome.seats["senate"];
        let pres = &genome.seats["president"];
        if lh.family == sen.family {
            return false;
        }
        if pres.model == lh.model || pres.model == sen.model {
            return false;
        }
        self.express(genome, base).is_ok()
    }

    fn check_phenotype(&self, base: &Value, candidate: &Value) -> Vec<Breach> {
        crate::guard::check_parlamento_catalog(base, candidate)
    }
}
