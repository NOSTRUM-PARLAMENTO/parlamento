use std::collections::BTreeMap;
use std::io::Write;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::budget::Mode;
use crate::fitness::{compare_fitness, sanitize_unit, Fitness};
use crate::genome::Genome;
use crate::genome_v2::{AgentGenome, CritiqueMode, MetaLocus, MIN_EPSILON};
use crate::mutate::Rng;

/// 3 x 3 x 3 x 3 = 81 orthogonal behavioral descriptor cells.
pub const GRID_BINS: usize = 3;
pub const GRID_DIMS: usize = 4;
pub const GRID_SIZE: usize = 81;

pub const PARETO_MIN_CELLS: usize = 3;
pub const PARETO_MAX_CELLS: usize = 5;

/// Discrete 4D behavioral coordinates `(rigor, efficiency, posture, diversity)`, each in `0..=2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CellCoord(pub [u8; GRID_DIMS]);

impl CellCoord {
    pub fn cell_id(self) -> usize {
        let [a, b, c, d] = self.0;
        ((a as usize) * 27) + ((b as usize) * 9) + ((c as usize) * 3) + (d as usize)
    }

    pub fn from_id(id: usize) -> Option<Self> {
        if id >= GRID_SIZE {
            return None;
        }
        let a = (id / 27) as u8;
        let b = ((id / 9) % 3) as u8;
        let c = ((id / 3) % 3) as u8;
        let d = (id % 3) as u8;
        Some(Self([a, b, c, d]))
    }

    pub fn l1_distance(self, other: Self) -> u32 {
        self.0
            .iter()
            .zip(other.0.iter())
            .map(|(&x, &y)| x.abs_diff(y) as u32)
            .sum()
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn proof_cell_coord_bijection_in_0_81() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let d: u8 = kani::any();
        kani::assume(a < 3 && b < 3 && c < 3 && d < 3);
        let coord = CellCoord([a, b, c, d]);
        let id = coord.cell_id();
        assert!(id < GRID_SIZE);
        assert_eq!(CellCoord::from_id(id), Some(coord));
    }
}

/// Maps an `(AgentGenome, Fitness)` into one of the 81 MAP-Elites cells.
pub fn describe_behavior(genome: &AgentGenome, fitness: &Fitness) -> CellCoord {
    // Axis 0: Debate rigor (0 = fast/RedTeam, 1 = balanced, 2 = deep/3-round/BP).
    let rigor = match &genome.colosseum {
        Some(col) => {
            let r_bin = (col.rounds.saturating_sub(1)).min(2);
            let f_bin = col.format.rigor_level().min(2);
            (r_bin as u16 + f_bin as u16).div_ceil(2).min(2) as u8
        }
        None => 1,
    };

    // Axis 1: Token efficiency tier (0 = heavy, 1 = medium, 2 = lean).
    let ef = sanitize_unit(fitness.ef);
    let efficiency = if ef >= 0.67 {
        2
    } else if ef >= 0.33 {
        1
    } else {
        0
    };

    // Axis 2: Risk / rubric posture (0 = speed, 1 = balanced, 2 = risk/reversibility strict).
    let posture = match &genome.colosseum {
        Some(col) => col.rubric.posture_bin(),
        None => 1,
    };

    // Axis 3: Structural diversity (active skill loci + blind/adversarial critique).
    let active_skills: usize = genome.expr.values().map(|s| s.len()).sum();
    let critique_bonus: usize = match &genome.colosseum {
        Some(col)
            if col.blind_judge
                && matches!(
                    col.critique,
                    CritiqueMode::Premortem | CritiqueMode::DeletionTest
                ) =>
        {
            2
        }
        Some(col) if col.blind_judge => 1,
        _ => 0,
    };
    let div_score = active_skills + critique_bonus;
    let diversity = if div_score >= 4 {
        2
    } else if div_score >= 2 {
        1
    } else {
        0
    };

    CellCoord([rigor, efficiency, posture, diversity])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Elite {
    pub h: String,
    /// Verifiable parent genome hash (`Plan 035` MC-B2); `None` only for Gen 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub cell: usize,
    pub coord: CellCoord,
    pub mode: Mode,
    pub z: AgentGenome,
    pub f: Fitness,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveSummary {
    pub grid_size: usize,
    pub replay_filled: usize,
    pub replay_eligible: usize,
    pub behavioral_filled: usize,
    pub frontier_cells: Vec<usize>,
    pub coverage: f64,
    /// Quality-Diversity score across eligible behavioral elites (or replay elites when behavioral is empty, `Plan 037` L0-05).
    #[serde(default)]
    pub qd_score: f64,
}

/// Streams `serde_json` output straight into SHA-256 (no intermediate `Vec`). The hand-written
/// canonical serializer was removed in `Plan 042` XL-09: it only saved 4.2 % on the evolution loop.
struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_json(value: &impl Serialize) -> String {
    let mut w = HashWriter(Sha256::new());
    // Genomes hold only strings, sets, maps, integers and finite floats: serialization cannot fail.
    let _ = serde_json::to_writer(&mut w, value);
    crate::hex_encode(&w.0.finalize())
}

pub(crate) fn hash_genome(g: &Genome) -> String {
    hash_json(g)
}

pub(crate) fn hash_agent_genome(g: &AgentGenome) -> String {
    hash_json(g)
}

#[derive(Clone, Copy)]
struct ParetoCand<'a> {
    e: &'a Elite,
    ef: f64,
    r: u8,
    p: u8,
    d: u8,
}

/// Two-level MAP-Elites archive (`Plan 016` P16-09):
/// - Level 1 (`replay`, 0 tok): illuminates up to 81 cells; only grants eligibility (`el`) + `ef`.
/// - Level 2 (`behavioral`): stores real holdout `a` and `w` for 3–5 Pareto frontier cells.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MapElitesArchive {
    /// Level 1 (0-token replay illumination, up to 81 cells).
    pub replay: BTreeMap<usize, Elite>,
    /// Level 2 (behavioral holdout elites — never overwritten by replay).
    pub behavioral: BTreeMap<usize, Elite>,
}

impl MapElitesArchive {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a `replay` evaluation into Level 1.
    /// Anti-Goodhart invariant: `replay` zeroes `a` and `w` inside the Level-1 record so a 0-token
    /// verifier can only grant eligibility (`el`) and efficiency (`ef`), never behavioral win-rate.
    pub fn insert_replay(&mut self, genome: AgentGenome, fitness: Fitness) -> bool {
        self.insert_replay_with_parent(genome, fitness, None)
    }

    fn insert_into(
        map: &mut BTreeMap<usize, Elite>,
        genome: AgentGenome,
        fitness: Fitness,
        parent_id: Option<String>,
        mode: Mode,
    ) -> bool {
        let coord = describe_behavior(&genome, &fitness);
        let cell = coord.cell_id();
        let replace = match map.get(&cell) {
            None => true,
            Some(current) => compare_fitness(&fitness, &current.f)
                .then_with(|| genome.complexity_cost().cmp(&current.z.complexity_cost()))
                .is_lt(),
        };
        if replace {
            let h = hash_agent_genome(&genome);
            map.insert(
                cell,
                Elite {
                    h,
                    parent_id,
                    cell,
                    coord,
                    mode,
                    z: genome,
                    f: fitness,
                },
            );
        }
        replace
    }

    /// Inserts a `replay` evaluation into Level 1 recording its verifiable `parent_id` (`MC-B2`).
    pub fn insert_replay_with_parent(
        &mut self,
        genome: AgentGenome,
        mut fitness: Fitness,
        parent_id: Option<String>,
    ) -> bool {
        fitness.a = 0.0;
        fitness.w = 0.0;
        Self::insert_into(&mut self.replay, genome, fitness, parent_id, Mode::Replay)
    }

    /// Inserts a `behavioral` holdout evaluation into Level 2.
    pub fn insert_behavioral(&mut self, genome: AgentGenome, fitness: Fitness) -> bool {
        self.insert_behavioral_with_parent(genome, fitness, None)
    }

    /// Inserts a `behavioral` holdout evaluation into Level 2 recording its verifiable `parent_id` (`MC-B2`).
    pub fn insert_behavioral_with_parent(
        &mut self,
        genome: AgentGenome,
        fitness: Fitness,
        parent_id: Option<String>,
    ) -> bool {
        Self::insert_into(
            &mut self.behavioral,
            genome,
            fitness,
            parent_id,
            Mode::Behavioral,
        )
    }

    /// Selects `3..=5` eligible Level-1 cells on the Pareto frontier (maximally spread in 4D grid)
    /// to receive scarce `behavioral` holdout quota.
    pub fn pareto_frontier(&self, target_cells: usize) -> Vec<&Elite> {
        let cap = target_cells.clamp(PARETO_MIN_CELLS, PARETO_MAX_CELLS);
        let Some(dummy) = self.replay.values().find(|e| e.f.el) else {
            return Vec::new();
        };

        let mut elig = [ParetoCand {
            e: dummy,
            ef: 0.0,
            r: 0,
            p: 0,
            d: 0,
        }; GRID_SIZE];
        let mut n_elig = 0usize;
        for e in self.replay.values() {
            if e.f.el && n_elig < GRID_SIZE {
                elig[n_elig] = ParetoCand {
                    e,
                    ef: sanitize_unit(e.f.ef),
                    r: e.coord.0[0],
                    p: e.coord.0[2],
                    d: e.coord.0[3],
                };
                n_elig += 1;
            }
        }

        // Sort once by (ef desc, cell asc). Any dominating `other` must have `other.ef >= cand.ef`,
        // and surviving `front` elements are already in deterministic order.
        let elig_slice = &mut elig[..n_elig];
        elig_slice.sort_by(|a, b| b.ef.total_cmp(&a.ef).then_with(|| a.e.cell.cmp(&b.e.cell)));

        let mut pool = [ParetoCand {
            e: dummy,
            ef: 0.0,
            r: 0,
            p: 0,
            d: 0,
        }; GRID_SIZE];
        let mut n_front = 0usize;
        let mut in_front = [false; GRID_SIZE];

        for i in 0..n_elig {
            let c = elig_slice[i];
            let mut dominated = false;
            for o in &elig_slice[..i] {
                if o.e.cell != c.e.cell
                    && o.r >= c.r
                    && o.p >= c.p
                    && o.d >= c.d
                    && (o.ef > c.ef || o.r > c.r || o.p > c.p || o.d > c.d)
                {
                    dominated = true;
                    break;
                }
            }
            if !dominated {
                let mut j = i + 1;
                while j < n_elig && elig_slice[j].ef == c.ef {
                    let o = elig_slice[j];
                    if o.e.cell != c.e.cell
                        && o.r >= c.r
                        && o.p >= c.p
                        && o.d >= c.d
                        && (o.r > c.r || o.p > c.p || o.d > c.d)
                    {
                        dominated = true;
                        break;
                    }
                    j += 1;
                }
            }
            if !dominated {
                pool[n_front] = c;
                in_front[c.e.cell] = true;
                n_front += 1;
            }
        }

        // If the strict Pareto front has fewer than `cap` cells, pad from remaining eligible elites
        // in BTreeMap (ascending cell id) order, then pick by max-min L1 distance in the 4D grid.
        let mut n_pool = n_front;
        if n_front < cap {
            for e in self.replay.values() {
                if e.f.el && !in_front[e.cell] && n_pool < GRID_SIZE {
                    in_front[e.cell] = true;
                    pool[n_pool] = ParetoCand {
                        e,
                        ef: sanitize_unit(e.f.ef),
                        r: e.coord.0[0],
                        p: e.coord.0[2],
                        d: e.coord.0[3],
                    };
                    n_pool += 1;
                }
            }
        }

        let mut selected: Vec<&Elite> = Vec::with_capacity(cap);
        let mut taken = [false; GRID_SIZE];
        let mut min_dist = [0u32; GRID_SIZE];

        if n_front > 0 {
            let first = pool[0].e;
            taken[first.cell] = true;
            selected.push(first);
            let fc = first.coord;
            for idx in 0..n_pool {
                min_dist[idx] = fc.l1_distance(pool[idx].e.coord);
            }
        }

        while selected.len() < cap && selected.len() < n_pool {
            let mut best_idx = usize::MAX;
            let mut best_d = 0u32;
            for (idx, &cand) in pool[..n_pool].iter().enumerate() {
                if taken[cand.e.cell] {
                    continue;
                }
                let d = min_dist[idx];
                let replace = if best_idx == usize::MAX {
                    true
                } else {
                    let b = pool[best_idx];
                    d.cmp(&best_d)
                        .then_with(|| cand.ef.total_cmp(&b.ef))
                        .then_with(|| b.e.cell.cmp(&cand.e.cell))
                        .is_ge()
                };
                if replace {
                    best_idx = idx;
                    best_d = d;
                }
            }
            if best_idx == usize::MAX {
                break;
            }
            let next = pool[best_idx].e;
            taken[next.cell] = true;
            let nc = next.coord;
            for idx in 0..n_pool {
                if !taken[pool[idx].e.cell] {
                    let d = nc.l1_distance(pool[idx].e.coord);
                    if d < min_dist[idx] {
                        min_dist[idx] = d;
                    }
                }
            }
            selected.push(next);
        }
        selected
    }

    /// Selects a parent from the archive using `MetaLocus.epsilon` (hard floor `>= 0.15`):
    /// - With probability `epsilon`: uniform random stepping stone across all occupied cells.
    /// - Otherwise: exploits the Pareto frontier (or behavioral elites if present).
    pub fn pick_parent<'a>(&'a self, meta: &MetaLocus, rng: &mut Rng) -> Option<&'a Elite> {
        let n = self.replay.len();
        if n == 0 {
            return None;
        }
        let effective_eps = if meta.epsilon.is_finite() {
            meta.epsilon.clamp(MIN_EPSILON, 1.0)
        } else {
            MIN_EPSILON
        };
        let roll = (rng.below(10_000) as f64) / 10_000.0;
        if roll < effective_eps {
            return self.replay.values().nth(rng.below(n));
        }

        if !self.behavioral.is_empty() {
            if self.behavioral.len() <= GRID_SIZE {
                let mut buf: [Option<&Elite>; GRID_SIZE] = [None; GRID_SIZE];
                let mut k = 0usize;
                for e in self.behavioral.values() {
                    if e.f.el {
                        buf[k] = Some(e);
                        k += 1;
                    }
                }
                if k > 0 {
                    return buf[rng.below(k)];
                }
            } else {
                let beh = self.behavioral.values().filter(|e| e.f.el);
                let k = beh.clone().count();
                if k > 0 {
                    return beh.clone().nth(rng.below(k));
                }
            }
        }

        let frontier = self.pareto_frontier(PARETO_MAX_CELLS);
        if !frontier.is_empty() {
            return Some(frontier[rng.below(frontier.len())]);
        }
        self.replay.values().nth(rng.below(n))
    }

    /// Quality-Diversity score (`Plan 037` L0-05): sum of scalar fitness across eligible elites.
    /// Uses Level-2 (`behavioral`) elites when present, otherwise Level-1 (`replay`) elites.
    pub fn qd_score(&self) -> f64 {
        let score_elite = |e: &Elite| -> f64 {
            if !e.f.el {
                return 0.0;
            }
            0.55 * sanitize_unit(e.f.a)
                + 0.20 * sanitize_unit(e.f.cov)
                + 0.15 * sanitize_unit(e.f.w)
                + 0.10 * sanitize_unit(e.f.ef)
        };
        if !self.behavioral.is_empty() {
            self.behavioral.values().map(score_elite).sum()
        } else {
            self.replay.values().map(score_elite).sum()
        }
    }

    pub fn summary(&self) -> ArchiveSummary {
        let replay_filled = self.replay.len();
        let replay_eligible = self.replay.values().filter(|e| e.f.el).count();
        let behavioral_filled = self.behavioral.len();
        let frontier_cells = self
            .pareto_frontier(PARETO_MAX_CELLS)
            .into_iter()
            .map(|e| e.cell)
            .collect();
        ArchiveSummary {
            grid_size: GRID_SIZE,
            replay_filled,
            replay_eligible,
            behavioral_filled,
            frontier_cells,
            coverage: replay_filled as f64 / GRID_SIZE as f64,
            qd_score: self.qd_score(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::genome_v2::{ColosseumGenome, DebateFormat, RubricWeights};

    fn sample_genome(skill_count: usize, rounds: u8) -> AgentGenome {
        let mut expr = BTreeMap::new();
        let mut targets = BTreeSet::new();
        for i in 0..skill_count {
            targets.insert(format!("c{i}"));
        }
        expr.insert("s1".into(), targets);
        AgentGenome {
            seats: BTreeMap::new(),
            expr,
            colosseum: Some(ColosseumGenome {
                format: DebateFormat::Dialectic,
                rounds,
                rubric: RubricWeights::default(),
                critique: CritiqueMode::DeletionTest,
                blind_judge: true,
                ..ColosseumGenome::default()
            }),
            meta: None,
        }
    }

    fn sample_fitness(h: &str) -> Fitness {
        Fitness {
            h: h.into(),
            el: true,
            has_behavioral: true,
            a: 0.9,
            cov: 1.0,
            w: 0.5,
            ef: 0.8,
            amp: 1.0,
            tok: 4000.0,
            n: 5,
        }
    }

    #[test]
    fn archive_breaks_fitness_tie_with_lower_genome_complexity_cost() {
        let mut archive = MapElitesArchive::new();
        let bloated = sample_genome(3, 2);
        let parsimonious = sample_genome(2, 2);
        assert!(parsimonious.complexity_cost() < bloated.complexity_cost());
        assert_eq!(
            describe_behavior(&bloated, &sample_fitness("b")),
            describe_behavior(&parsimonious, &sample_fitness("p"))
        );

        assert!(archive.insert_behavioral(bloated.clone(), sample_fitness(&bloated.hash())));
        assert!(archive.insert_behavioral(parsimonious.clone(), sample_fitness(&parsimonious.hash())));
        assert!(!archive.insert_behavioral(bloated.clone(), sample_fitness(&bloated.hash())));

        let cell = describe_behavior(&parsimonious, &sample_fitness("p")).cell_id();
        assert_eq!(archive.behavioral[&cell].h, parsimonious.hash());
    }
}
