use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::budget::Mode;
use crate::fitness::{compare_fitness, sanitize_unit, Fitness};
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

/// Maps an `(AgentGenome, Fitness)` into one of the 81 MAP-Elites cells.
pub fn describe_behavior(genome: &AgentGenome, fitness: &Fitness) -> CellCoord {
    // Axis 0: Debate rigor (0 = fast/RedTeam, 1 = balanced, 2 = deep/3-round/BP).
    let rigor = match &genome.colosseum {
        Some(col) => {
            let r_bin = (col.rounds.saturating_sub(1)).min(2);
            let f_bin = col.format.rigor_level().min(2);
            ((r_bin as u16 + f_bin as u16 + 1) / 2).min(2) as u8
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

    /// Inserts a `replay` evaluation into Level 1 recording its verifiable `parent_id` (`MC-B2`).
    pub fn insert_replay_with_parent(
        &mut self,
        genome: AgentGenome,
        mut fitness: Fitness,
        parent_id: Option<String>,
    ) -> bool {
        fitness.a = 0.0;
        fitness.w = 0.0;
        let coord = describe_behavior(&genome, &fitness);
        let cell = coord.cell_id();
        let h = genome.hash();
        let candidate = Elite {
            h,
            parent_id,
            cell,
            coord,
            mode: Mode::Replay,
            z: genome,
            f: fitness,
        };
        let replace = match self.replay.get(&cell) {
            None => true,
            Some(current) => compare_fitness(&candidate.f, &current.f).is_lt(),
        };
        if replace {
            self.replay.insert(cell, candidate);
        }
        replace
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
        let coord = describe_behavior(&genome, &fitness);
        let cell = coord.cell_id();
        let h = genome.hash();
        let candidate = Elite {
            h,
            parent_id,
            cell,
            coord,
            mode: Mode::Behavioral,
            z: genome,
            f: fitness,
        };
        let replace = match self.behavioral.get(&cell) {
            None => true,
            Some(current) => compare_fitness(&candidate.f, &current.f).is_lt(),
        };
        if replace {
            self.behavioral.insert(cell, candidate);
        }
        replace
    }

    /// Selects `3..=5` eligible Level-1 cells on the Pareto frontier (maximally spread in 4D grid)
    /// to receive scarce `behavioral` holdout quota.
    pub fn pareto_frontier(&self, target_cells: usize) -> Vec<&Elite> {
        let cap = target_cells.clamp(PARETO_MIN_CELLS, PARETO_MAX_CELLS);
        let eligible: Vec<&Elite> = self.replay.values().filter(|e| e.f.el).collect();
        if eligible.is_empty() {
            return Vec::new();
        }

        // Objectives to maximize on Level 1: (ef, rigor, posture, diversity).
        let obj = |e: &Elite| -> (f64, u8, u8, u8) {
            (sanitize_unit(e.f.ef), e.coord.0[0], e.coord.0[2], e.coord.0[3])
        };

        let mut front: Vec<&Elite> = eligible
            .iter()
            .copied()
            .filter(|cand| {
                let (ef_c, r_c, p_c, d_c) = obj(cand);
                !eligible.iter().any(|other| {
                    if other.cell == cand.cell {
                        return false;
                    }
                    let (ef_o, r_o, p_o, d_o) = obj(other);
                    let ge_all = ef_o >= ef_c && r_o >= r_c && p_o >= p_c && d_o >= d_c;
                    let gt_any = ef_o > ef_c || r_o > r_c || p_o > p_c || d_o > d_c;
                    ge_all && gt_any
                })
            })
            .collect();

        // Deterministic sort: highest efficiency first, then cell id.
        front.sort_by(|a, b| {
            sanitize_unit(b.f.ef)
                .total_cmp(&sanitize_unit(a.f.ef))
                .then_with(|| a.cell.cmp(&b.cell))
        });

        // If the strict Pareto front has fewer than `cap` cells, pad from remaining eligible elites
        // ordered by max-min distance in the 4D grid so we cover 3–5 diverse niches when available.
        let mut selected: Vec<&Elite> = Vec::with_capacity(cap);
        if let Some(first) = front.first().copied() {
            selected.push(first);
        }

        let pool: Vec<&Elite> = if front.len() >= cap {
            front
        } else {
            let mut combined = front;
            for e in &eligible {
                if !combined.iter().any(|x| x.cell == e.cell) {
                    combined.push(*e);
                }
            }
            combined
        };

        while selected.len() < cap && selected.len() < pool.len() {
            let best_next = pool
                .iter()
                .copied()
                .filter(|cand| !selected.iter().any(|s| s.cell == cand.cell))
                .max_by(|a, b| {
                    let dist_a = selected
                        .iter()
                        .map(|s| s.coord.l1_distance(a.coord))
                        .min()
                        .unwrap_or(0);
                    let dist_b = selected
                        .iter()
                        .map(|s| s.coord.l1_distance(b.coord))
                        .min()
                        .unwrap_or(0);
                    dist_a
                        .cmp(&dist_b)
                        .then_with(|| sanitize_unit(a.f.ef).total_cmp(&sanitize_unit(b.f.ef)))
                        .then_with(|| b.cell.cmp(&a.cell))
                });
            match best_next {
                Some(next) => selected.push(next),
                None => break,
            }
        }
        selected
    }

    /// Selects a parent from the archive using `MetaLocus.epsilon` (hard floor `>= 0.15`):
    /// - With probability `epsilon`: uniform random stepping stone across all occupied cells.
    /// - Otherwise: exploits the Pareto frontier (or behavioral elites if present).
    pub fn pick_parent<'a>(&'a self, meta: &MetaLocus, rng: &mut Rng) -> Option<&'a Elite> {
        let all: Vec<&Elite> = self.replay.values().collect();
        if all.is_empty() {
            return None;
        }
        let effective_eps = if meta.epsilon.is_finite() {
            meta.epsilon.clamp(MIN_EPSILON, 1.0)
        } else {
            MIN_EPSILON
        };
        let roll = (rng.below(10_000) as f64) / 10_000.0;
        if roll < effective_eps {
            return Some(all[rng.below(all.len())]);
        }

        let beh_eligible: Vec<&Elite> = self.behavioral.values().filter(|e| e.f.el).collect();
        if !beh_eligible.is_empty() {
            return Some(beh_eligible[rng.below(beh_eligible.len())]);
        }

        let frontier = self.pareto_frontier(PARETO_MAX_CELLS);
        if !frontier.is_empty() {
            return Some(frontier[rng.below(frontier.len())]);
        }
        Some(all[rng.below(all.len())])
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
        }
    }
}
