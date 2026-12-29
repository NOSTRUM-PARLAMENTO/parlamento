// Copia literal de la implementación v2 de MAP-Elites y su bucle evolutivo en `darwin-core`
// (`archive.rs`, `genome.rs`, `genome_v2.rs`, `mutate.rs` y `lib.rs::sha256_json_hex`) previa a v3.
// Sirve como oráculo diferencial de equivalencia bit a bit. Única adaptación: usa el orden de
// fitness vigente (`darwin_core::fitness::compare_fitness`) y el desempate por `complexity_cost`
// del Plan 038 de endurecimiento CPU; el resto no se edita.
#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::Write;

use darwin_core::archive::{
    describe_behavior, ArchiveSummary, CellCoord, Elite, GRID_SIZE, PARETO_MAX_CELLS,
    PARETO_MIN_CELLS,
};
use darwin_core::budget::Mode;
use darwin_core::fitness::{compare_fitness, sanitize_unit, Fitness};
use darwin_core::genome::{Genome, Niche, LOCI};
use darwin_core::genome_v2::{AgentGenome, MetaLocus, MIN_EPSILON};
use darwin_core::mutate::{Op, Rng, Variant, Viability};
use darwin_core::{Code, Fault, Res};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

const ATTEMPTS: usize = 64;
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = vec![0u8; bytes.len() * 2];
    for (dst, &b) in out.chunks_exact_mut(2).zip(bytes) {
        dst[0] = HEX_LOWER[usize::from(b >> 4)];
        dst[1] = HEX_LOWER[usize::from(b & 0x0f)];
    }
    String::from_utf8(out).expect("ascii hex")
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn sha256_json_hex<T: Serialize>(value: &T) -> String {
    let mut w = HashWriter(Sha256::new());
    if serde_json::to_writer(&mut w, value).is_ok() {
        hex_encode(&w.0.finalize())
    } else {
        hex_encode(&Sha256::digest([]))
    }
}


pub fn hash_genome(g: &Genome) -> String {
    sha256_json_hex(g)
}

pub fn hash_agent_genome(g: &AgentGenome) -> String {
    sha256_json_hex(g)
}

pub fn mutate_v2(this: &AgentGenome, niche: &Niche, rng: &mut Rng) -> Option<AgentGenome> {
    let meta = this.meta.unwrap_or_default().clamped();
    let steps = meta.step_scale as usize;
    let mut child = this.clone();
    let mut changed = false;
    let mut flips: Option<Vec<(&String, &String)>> = None;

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
        if rng.below(100) < 15 {
            let next_meta = meta.mutate(rng);
            if child.meta != Some(next_meta) {
                child.meta = Some(next_meta);
                changed = true;
                continue;
            }
        }
        let flips = flips.get_or_insert_with(|| {
            niche
                .roles
                .iter()
                .flat_map(|(skill, roles)| roles.iter().map(move |chamber| (skill, chamber)))
                .collect()
        });
        if !flips.is_empty() && rng.below(2) == 0 {
            let (skill, chamber) = flips[rng.below(flips.len())];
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

    if changed && child.is_valid() && child != *this {
        Some(child)
    } else {
        None
    }
}

pub fn cross_v2(this: &AgentGenome, other: &AgentGenome, rng: &mut Rng) -> Option<AgentGenome> {
    let mut child = this.clone();
    for (locus, seat) in &other.seats {
        if rng.below(2) == 1 {
            match child.seats.get_mut(locus) {
                Some(slot) => slot.clone_from(seat),
                None => {
                    child.seats.insert(locus.clone(), seat.clone());
                }
            }
        }
    }
    for (skill, set) in &other.expr {
        if rng.below(2) == 1 {
            match child.expr.get_mut(skill) {
                Some(slot) => slot.clone_from(set),
                None => {
                    child.expr.insert(skill.clone(), set.clone());
                }
            }
        }
    }
    if rng.below(2) == 1 && other.colosseum.is_some() {
        child.colosseum = other.colosseum.clone();
    }
    if rng.below(2) == 1 && other.meta.is_some() {
        child.meta = other.meta.map(MetaLocus::clamped);
    }
    if child.is_valid() && child != *this && child != *other {
        Some(child)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default)]
pub struct MapElitesArchive {
    pub replay: BTreeMap<usize, Elite>,
    pub behavioral: BTreeMap<usize, Elite>,
}

impl MapElitesArchive {
    pub fn new() -> Self {
        Self::default()
    }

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
        let coord: CellCoord = describe_behavior(&genome, &fitness);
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

    pub fn insert_behavioral(&mut self, genome: AgentGenome, fitness: Fitness) -> bool {
        self.insert_behavioral_with_parent(genome, fitness, None)
    }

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

    pub fn pareto_frontier(&self, target_cells: usize) -> Vec<&Elite> {
        let cap = target_cells.clamp(PARETO_MIN_CELLS, PARETO_MAX_CELLS);
        type ParetoObj = (f64, u8, u8, u8);
        let eligible: Vec<(&Elite, ParetoObj)> = self
            .replay
            .values()
            .filter(|e| e.f.el)
            .map(|e| (e, (sanitize_unit(e.f.ef), e.coord.0[0], e.coord.0[2], e.coord.0[3])))
            .collect();
        if eligible.is_empty() {
            return Vec::new();
        }

        let mut front: Vec<(&Elite, f64)> = eligible
            .iter()
            .filter(|(cand, (ef_c, r_c, p_c, d_c))| {
                !eligible.iter().any(|(other, (ef_o, r_o, p_o, d_o))| {
                    if other.cell == cand.cell {
                        return false;
                    }
                    let ge_all = ef_o >= ef_c && r_o >= r_c && p_o >= p_c && d_o >= d_c;
                    let gt_any = ef_o > ef_c || r_o > r_c || p_o > p_c || d_o > d_c;
                    ge_all && gt_any
                })
            })
            .map(|(e, o)| (*e, o.0))
            .collect();

        front.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cell.cmp(&b.0.cell)));

        let mut selected: Vec<(&Elite, f64)> = Vec::with_capacity(cap);
        let mut taken = [false; GRID_SIZE];
        if let Some(first) = front.first().copied() {
            taken[first.0.cell] = true;
            selected.push(first);
        }

        let pool: Vec<(&Elite, f64)> = if front.len() >= cap {
            front
        } else {
            let mut in_pool = [false; GRID_SIZE];
            let mut combined = front;
            for (e, _) in &combined {
                in_pool[e.cell] = true;
            }
            for (e, o) in &eligible {
                if !in_pool[e.cell] {
                    in_pool[e.cell] = true;
                    combined.push((*e, o.0));
                }
            }
            combined
        };

        let mut min_dist: Vec<u32> = if let Some(first) = selected.first() {
            pool.iter()
                .map(|(e, _)| first.0.coord.l1_distance(e.coord))
                .collect()
        } else {
            Vec::new()
        };

        while selected.len() < cap && selected.len() < pool.len() {
            let mut best: Option<((&Elite, f64), u32)> = None;
            for (idx, &cand) in pool.iter().enumerate() {
                if taken[cand.0.cell] {
                    continue;
                }
                let d = min_dist[idx];
                let replace = match best {
                    None => true,
                    Some((b, bd)) => d
                        .cmp(&bd)
                        .then_with(|| cand.1.total_cmp(&b.1))
                        .then_with(|| b.0.cell.cmp(&cand.0.cell))
                        .is_ge(),
                };
                if replace {
                    best = Some((cand, d));
                }
            }
            match best {
                Some((next, _)) => {
                    taken[next.0.cell] = true;
                    let nc = next.0.coord;
                    for (idx, (e, _)) in pool.iter().enumerate() {
                        if !taken[e.cell] {
                            let d = nc.l1_distance(e.coord);
                            if d < min_dist[idx] {
                                min_dist[idx] = d;
                            }
                        }
                    }
                    selected.push(next);
                }
                None => break,
            }
        }
        selected.into_iter().map(|(e, _)| e).collect()
    }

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

        let beh = self.behavioral.values().filter(|e| e.f.el);
        let k = beh.clone().count();
        if k > 0 {
            return beh.clone().nth(rng.below(k));
        }

        let frontier = self.pareto_frontier(PARETO_MAX_CELLS);
        if !frontier.is_empty() {
            return Some(frontier[rng.below(frontier.len())]);
        }
        self.replay.values().nth(rng.below(n))
    }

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

pub fn genesis(z: Genome) -> Variant {
    Variant {
        h: hash_genome(&z),
        p: Vec::new(),
        g: 0,
        o: Vec::new(),
        z,
    }
}

fn flips_of(niche: &Niche) -> Vec<(&String, &String)> {
    niche
        .roles
        .iter()
        .flat_map(|(skill, roles)| roles.iter().map(move |chamber| (skill, chamber)))
        .collect()
}

fn point(z: &Genome, flips: &[(&String, &String)], rng: &mut Rng) -> Option<(Genome, Op)> {
    if !flips.is_empty() && rng.below(3) < 2 {
        let (skill, chamber) = flips[rng.below(flips.len())];
        let mut child = z.clone();
        let set = match child.expr.get_mut(skill.as_str()) {
            Some(set) => set,
            None => child.expr.entry(skill.clone()).or_default(),
        };
        if !set.remove(chamber.as_str()) {
            set.insert(chamber.clone());
        }
        return Some((
            child,
            Op::Flip {
                s: skill.clone(),
                c: chamber.clone(),
            },
        ));
    }
    let a = LOCI[rng.below(LOCI.len())];
    let b = LOCI[rng.below(LOCI.len())];
    if a == b || !z.seats.contains_key(a) || !z.seats.contains_key(b) {
        return None;
    }
    let mut child = z.clone();
    let seat_a = child.seats.get(a)?.clone();
    let seat_b = child.seats.insert(b.to_string(), seat_a)?;
    child.seats.insert(a.to_string(), seat_b);
    Some((
        child,
        Op::Swap {
            a: a.to_string(),
            b: b.to_string(),
        },
    ))
}

pub fn mutate(
    parent: &Variant,
    niche: &Niche,
    rng: &mut Rng,
    viable: &impl Viability,
) -> Res<Variant> {
    let flips = flips_of(niche);
    for _ in 0..ATTEMPTS {
        let Some((z, op)) = point(&parent.z, &flips, rng) else {
            continue;
        };
        if !viable(&z) {
            continue;
        }
        let h = hash_genome(&z);
        if h != parent.h {
            return Ok(Variant {
                h,
                p: vec![parent.h.clone()],
                g: parent.g + 1,
                o: vec![op],
                z,
            });
        }
    }
    Err(Fault::new(
        Code::Viable,
        json!({ "p": parent.h, "tries": ATTEMPTS }),
    ))
}

pub fn cross(a: &Variant, b: &Variant, rng: &mut Rng, viable: &impl Viability) -> Res<Variant> {
    for _ in 0..ATTEMPTS {
        let mut z = a.z.clone();
        for (locus, seat) in &b.z.seats {
            if rng.below(2) == 1 {
                match z.seats.get_mut(locus) {
                    Some(slot) => slot.clone_from(seat),
                    None => {
                        z.seats.insert(locus.clone(), seat.clone());
                    }
                }
            }
        }
        for (skill, set) in &b.z.expr {
            if rng.below(2) == 1 {
                match z.expr.get_mut(skill) {
                    Some(slot) => slot.clone_from(set),
                    None => {
                        z.expr.insert(skill.clone(), set.clone());
                    }
                }
            }
        }
        if !viable(&z) {
            continue;
        }
        let h = hash_genome(&z);
        if h != a.h && h != b.h {
            return Ok(Variant {
                h,
                p: vec![a.h.clone(), b.h.clone()],
                g: a.g.max(b.g) + 1,
                o: vec![Op::Cross { w: b.h.clone() }],
                z,
            });
        }
    }
    Err(Fault::new(
        Code::Viable,
        json!({ "p": [a.h, b.h], "tries": ATTEMPTS }),
    ))
}

pub fn brood(
    parent: &Variant,
    mate: Option<&Variant>,
    niche: &Niche,
    seed: u64,
    n: usize,
    viable: &impl Viability,
) -> Res<Vec<Variant>> {
    let mut rng = Rng::new(seed);
    let mut out: Vec<Variant> = Vec::new();
    for _ in 0..ATTEMPTS {
        if out.len() == n {
            break;
        }
        let child = match mate {
            Some(other) if out.is_empty() => cross(parent, other, &mut rng, viable),
            _ => mutate(parent, niche, &mut rng, viable),
        };
        if let Ok(child) = child {
            if !out.iter().any(|item| item.h == child.h) {
                out.push(child);
            }
        }
    }
    if out.len() < n {
        return Err(Fault::new(
            Code::Viable,
            json!({ "want": n, "got": out.len() }),
        ));
    }
    Ok(out)
}
