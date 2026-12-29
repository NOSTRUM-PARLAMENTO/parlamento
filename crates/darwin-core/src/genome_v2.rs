use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::genome::{Genome, Niche, Seat, LOCI};
use crate::guard::Breach;
use crate::mutate::{build_merged, flips_count, merged_differs, nth_flip, CoinBits, Rng};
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

    /// Structural complexity cost (active skill bindings + debate overhead) for parsimony tie-breaking.
    pub fn complexity_cost(&self) -> usize {
        let skills: usize = self.expr.values().map(BTreeSet::len).sum();
        let debate = self.colosseum.as_ref().map_or(0, |col| {
            usize::from(col.rounds.saturating_sub(1)) + usize::from(col.format.rigor_level())
        });
        skills + debate
    }

    pub fn hash(&self) -> String {
        crate::archive::hash_agent_genome(self)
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

        // Fast path for `step_scale == 1`: defer cloning `self` until a valid change occurs.
        if steps == 1 {
            let roll = (rng.below(100) as f64) / 100.0;
            if roll < meta.colosseum_rate {
                let base_col = self.colosseum.clone().unwrap_or_default();
                if let Some((next_col, _)) = base_col.mutate_point(rng) {
                    if !next_col.is_valid() || !self.meta.as_ref().is_none_or(MetaLocus::is_valid) {
                        return None;
                    }
                    if self.colosseum.as_ref() == Some(&next_col) {
                        return None;
                    }
                    let mut child = self.clone();
                    child.colosseum = Some(next_col);
                    return Some(child);
                }
            }
            if rng.below(100) < 15 {
                let next_meta = meta.mutate(rng);
                if self.meta != Some(next_meta) {
                    if !self.colosseum.as_ref().is_none_or(ColosseumGenome::is_valid)
                        || !next_meta.is_valid()
                    {
                        return None;
                    }
                    let mut child = self.clone();
                    child.meta = Some(next_meta);
                    return Some(child);
                }
            }
            let total_flips = flips_count(niche);
            if total_flips > 0 && rng.below(2) == 0 {
                let (skill, chamber) = nth_flip(niche, rng.below(total_flips))?;
                if !self.is_valid() {
                    return None;
                }
                let mut child = self.clone();
                let set = match child.expr.get_mut(skill.as_str()) {
                    Some(set) => set,
                    None => child.expr.entry(skill.clone()).or_default(),
                };
                if !set.remove(chamber.as_str()) {
                    set.insert(chamber.clone());
                }
                return Some(child);
            }
            let n = self.seats.len();
            if n >= 2 {
                let i = rng.below(n);
                let j = rng.below(n);
                if i != j {
                    let (lo, hi) = (i.min(j), i.max(j));
                    let mut vals = self.seats.values();
                    let a = vals.nth(lo)?;
                    let b = vals.nth(hi - lo - 1)?;
                    if a == b || !self.is_valid() {
                        return None;
                    }
                    let mut child = self.clone();
                    let mut mvals = child.seats.values_mut();
                    let ma = mvals.nth(lo)?;
                    let mb = mvals.nth(hi - lo - 1)?;
                    std::mem::swap(ma, mb);
                    return Some(child);
                }
            }
            return None;
        }

        // Multi-step path (`step_scale == 2`): clone once, zero-alloc flip selection.
        let mut child = self.clone();
        let mut changed = false;
        let mut total_flips: Option<usize> = None;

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
            let tf = *total_flips.get_or_insert_with(|| flips_count(niche));
            if tf > 0 && rng.below(2) == 0 {
                let (skill, chamber) = nth_flip(niche, rng.below(tf))?;
                let set = match child.expr.get_mut(skill.as_str()) {
                    Some(set) => set,
                    None => child.expr.entry(skill.clone()).or_default(),
                };
                if !set.remove(chamber.as_str()) {
                    set.insert(chamber.clone());
                }
                changed = true;
            } else {
                let n = child.seats.len();
                if n >= 2 {
                    let i = rng.below(n);
                    let j = rng.below(n);
                    if i != j {
                        let (lo, hi) = (i.min(j), i.max(j));
                        let mut vals = child.seats.values_mut();
                        let a = vals.nth(lo)?;
                        let b = vals.nth(hi - lo - 1)?;
                        std::mem::swap(a, b);
                        changed = true;
                    }
                }
            }
        }

        // When `child.is_valid()`, all floats in `MetaLocus` are finite and >= 0.10,
        // so structural equality matches canonical JSON equality without hashing.
        if changed && child.is_valid() && child != *self {
            Some(child)
        } else {
            None
        }
    }

    pub fn cross_v2(&self, other: &Self, rng: &mut Rng) -> Option<Self> {
        let seat_bits = CoinBits::draw(other.seats.len(), rng);
        let expr_bits = CoinBits::draw(other.expr.len(), rng);
        let take_col = rng.below(2) == 1 && other.colosseum.is_some();
        let take_meta = rng.below(2) == 1 && other.meta.is_some();

        let colosseum = if take_col {
            other.colosseum.clone()
        } else {
            self.colosseum.clone()
        };
        let meta = if take_meta {
            other.meta.map(MetaLocus::clamped)
        } else {
            self.meta
        };

        if !colosseum.as_ref().is_none_or(ColosseumGenome::is_valid)
            || !meta.as_ref().is_none_or(MetaLocus::is_valid)
        {
            return None;
        }

        let mut diff_this = colosseum != self.colosseum || meta != self.meta;
        let mut diff_other = colosseum != other.colosseum || meta != other.meta;

        if !diff_this || !diff_other {
            let (dt, do_) = merged_differs(&self.seats, &other.seats, &seat_bits);
            diff_this |= dt;
            diff_other |= do_;
        }
        if !diff_this || !diff_other {
            let (dt, do_) = merged_differs(&self.expr, &other.expr, &expr_bits);
            diff_this |= dt;
            diff_other |= do_;
        }
        if !diff_this || !diff_other {
            return None;
        }

        Some(Self {
            seats: build_merged(&self.seats, &other.seats, &seat_bits),
            expr: build_merged(&self.expr, &other.expr, &expr_bits),
            colosseum,
            meta,
        })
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

/// Generates a deterministic GBNF grammar directly from the `AgentGenome` v2 mutation schema (`Plan 037` L2-01).
/// Constrained decoding uses this grammar so an SLM mutator can only emit schema-valid JSON diffs
/// before external verification by `D1-GUARD` in Rust.
pub fn export_gbnf() -> String {
    let chambers = LOCI
        .iter()
        .map(|l| format!("\"\\\"{l}\\\"\""))
        .collect::<Vec<_>>()
        .join(" | ");
    format!(
        concat!(
            "# Auto-generated from crates/darwin-core/src/genome_v2.rs (Plan 037 L2-01)\n",
            "root ::= \"{{\" ws \"\\\"op\\\":\" ws op \",\" ws \"\\\"chamber\\\":\" ws chamber \",\" ws \"\\\"critique\\\":\" ws critique \",\" ws \"\\\"blind_judge\\\":\" ws boolean \",\" ws \"\\\"epsilon\\\":\" ws unit-float ws \"}}\"\n",
            "op ::= \"\\\"flip\\\"\" | \"\\\"swap\\\"\" | \"\\\"cross\\\"\"\n",
            "chamber ::= {chambers}\n",
            "critique ::= \"\\\"red_team\\\"\" | \"\\\"dialectic\\\"\" | \"\\\"lincoln_douglas\\\"\" | \"\\\"british_parliamentary\\\"\"\n",
            "boolean ::= \"true\" | \"false\"\n",
            "unit-float ::= \"0.\" [0-9] [0-9]? | \"1.0\"\n",
            "ws ::= [ \\t\\n]*\n"
        ),
        chambers = chambers
    )
}
