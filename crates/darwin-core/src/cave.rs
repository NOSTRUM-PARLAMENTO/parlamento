//! `Plan 048` La Cueva: a rediscovery test of Darwin's own search, in the spirit of AutoML-Zero.
//!
//! A *cave* genome is the designed genome with every skill binding removed and its seats placed as
//! far as viability allows from where a person put them. If evolution started there climbs back to
//! the designed genome (or beats it), the operators and selection work; if it cannot, the distance
//! and the shortest path in operator steps say why. Everything here costs 0 tokens: the lane that
//! calls models is `darwin auto` with `cave` on a fresh island.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::genome::{Genome, Niche, LOCI};
use crate::mutate::{brood, Rng, Variant, Viability};
use crate::{Code, Fault, Res};

/// Upper bound of states the shortest-path search may visit (the real space has < 100).
pub const MAX_STATES: usize = 20_000;
/// Upper bound of generations `simulate` may run.
pub const MAX_SIM_GENERATIONS: usize = 200;

/// How far two genomes are, counted in the units the mutation operators move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Distance {
    /// Loci whose seat differs.
    pub seats: usize,
    /// `(skill, chamber)` bindings present in one genome and not the other.
    pub expr: usize,
    pub total: usize,
}

pub fn distance(a: &Genome, b: &Genome) -> Distance {
    let seats = LOCI
        .iter()
        .filter(|locus| a.seats.get(**locus) != b.seats.get(**locus))
        .count();
    let empty = BTreeSet::new();
    let skills: BTreeSet<&String> = a.expr.keys().chain(b.expr.keys()).collect();
    let expr = skills
        .into_iter()
        .map(|s| {
            let x = a.expr.get(s).unwrap_or(&empty);
            let y = b.expr.get(s).unwrap_or(&empty);
            x.symmetric_difference(y).count()
        })
        .sum();
    Distance {
        seats,
        expr,
        total: seats + expr,
    }
}

/// Every permutation of `items` in lexicographic index order (4 loci: 24).
fn permutations(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for rest in permutations(n - 1) {
        for at in 0..=rest.len() {
            let mut p = rest.clone();
            p.insert(at, n - 1);
            out.push(p);
        }
    }
    out.sort();
    out
}

/// The cave genome for `designed`: no skill expressed, seats permuted to the viable placement
/// farthest from the design (ties broken by `seed`). `E_VIABLE` if no placement is viable.
pub fn seed(designed: &Genome, seed: u64, viable: &impl Viability) -> Res<Genome> {
    let loci: Vec<&str> = LOCI
        .iter()
        .copied()
        .filter(|l| designed.seats.contains_key(*l))
        .collect();
    let seats: Vec<_> = loci.iter().map(|l| designed.seats[*l].clone()).collect();
    let expr: BTreeMap<String, BTreeSet<String>> = designed
        .expr
        .keys()
        .map(|s| (s.clone(), BTreeSet::new()))
        .collect();
    let mut best: Vec<(usize, Genome)> = Vec::new();
    for perm in permutations(loci.len()) {
        let mut z = Genome {
            seats: BTreeMap::new(),
            expr: expr.clone(),
        };
        for (i, locus) in loci.iter().enumerate() {
            z.seats.insert((*locus).to_string(), seats[perm[i]].clone());
        }
        if !viable(&z) {
            continue;
        }
        let d = distance(&z, designed).total;
        match best.first().map(|(bd, _)| *bd) {
            Some(bd) if d < bd => {}
            Some(bd) if d == bd => best.push((d, z)),
            _ => best = vec![(d, z)],
        }
    }
    if best.is_empty() {
        return Err(Fault::new(
            Code::Viable,
            json!({ "at": "cave.seed", "reason": "no_viable_placement" }),
        ));
    }
    let pick = Rng::new(seed).below(best.len());
    Ok(best.swap_remove(pick).1)
}

/// Shortest number of point mutations (`flip` inside the niche, `swap` of two loci) from `from` to
/// `to` through viable genomes. `None` if `to` is unreachable or the search exceeds [`MAX_STATES`].
/// `cross` is left out: it only recombines what two living genomes already have.
pub fn steps(from: &Genome, to: &Genome, niche: &Niche, viable: &impl Viability) -> Option<usize> {
    if from == to {
        return Some(0);
    }
    let key = |z: &Genome| z.hash();
    let target = key(to);
    let mut seen: BTreeSet<String> = BTreeSet::from([key(from)]);
    let mut queue: VecDeque<(Genome, usize)> = VecDeque::from([(from.clone(), 0)]);
    while let Some((z, depth)) = queue.pop_front() {
        for next in neighbours(&z, niche) {
            let h = key(&next);
            if h == target {
                return Some(depth + 1);
            }
            if seen.len() >= MAX_STATES {
                return None;
            }
            if viable(&next) && seen.insert(h) {
                queue.push_back((next, depth + 1));
            }
        }
    }
    None
}

fn neighbours(z: &Genome, niche: &Niche) -> Vec<Genome> {
    let mut out = Vec::new();
    for (skill, roles) in &niche.roles {
        for chamber in roles {
            let mut child = z.clone();
            let set = child.expr.entry(skill.clone()).or_default();
            if !set.remove(chamber) {
                set.insert(chamber.clone());
            }
            out.push(child);
        }
    }
    for (i, a) in LOCI.iter().enumerate() {
        for b in &LOCI[i + 1..] {
            let (Some(sa), Some(sb)) = (z.seats.get(*a), z.seats.get(*b)) else {
                continue;
            };
            if sa == sb {
                continue;
            }
            let mut child = z.clone();
            child.seats.insert((*a).to_string(), sb.clone());
            child.seats.insert((*b).to_string(), sa.clone());
            out.push(child);
        }
    }
    out
}

/// Where an island that started in the cave stands against the designed genome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaveReport {
    pub designed: String,
    pub cave: String,
    pub champion: String,
    /// Highest generation born on the island.
    pub generations: u32,
    pub d_cave: Distance,
    pub d_champion: Distance,
    /// Shortest path in point mutations from the cave to the design (`None`: unreachable).
    pub steps_from_cave: Option<usize>,
    pub steps_from_champion: Option<usize>,
    /// The designed genome was born on the island (alive or fossil).
    pub designed_born: bool,
    /// The champion *is* the designed genome.
    pub rediscovered: bool,
    /// The champion is strictly closer to the design than the cave.
    pub closer: bool,
}

/// `variants` is every genome of the island (living and fossils); `cave` its generation-0 genome.
pub fn report(
    designed: &Genome,
    cave: &Genome,
    champion: &Variant,
    variants: &[Variant],
    niche: &Niche,
    viable: &impl Viability,
) -> CaveReport {
    let designed_h = designed.hash();
    let d_cave = distance(cave, designed);
    let d_champion = distance(&champion.z, designed);
    CaveReport {
        designed: designed_h.clone(),
        cave: cave.hash(),
        champion: champion.h.clone(),
        generations: variants.iter().map(|v| v.g).max().unwrap_or(0),
        d_cave,
        d_champion,
        steps_from_cave: steps(cave, designed, niche, viable),
        steps_from_champion: steps(&champion.z, designed, niche, viable),
        designed_born: variants.iter().any(|v| v.h == designed_h),
        rediscovered: champion.h == designed_h,
        closer: d_champion.total < d_cave.total,
    }
}

/// Knobs of [`simulate`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SimSpec {
    pub seed: u64,
    pub generations: usize,
    /// Children per generation (`1..=MAX_N`).
    pub n: usize,
    /// Dev cases each evaluation runs, to price the rehearsal in campaign runs.
    pub cases: usize,
    /// Half-width of the uniform noise on the synthetic score (`0..=4`).
    pub noise: f64,
}

/// Outcome of a 0-token rehearsal of the campaign loop on a synthetic landscape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimReport {
    pub generations: usize,
    /// First generation whose champion was the designed genome (`None`: never within budget).
    pub found_at: Option<usize>,
    /// Behavioral runs the same loop would have paid for until `found_at` (or the whole budget).
    pub runs: usize,
    pub final_distance: Distance,
}

/// Rehearses `darwin auto` from the cave: each generation the champion breeds `n` children with the
/// real operators, and a child replaces it if its synthetic score is higher. The score is the
/// negative distance to the design plus uniform noise in `[-noise, noise]`, so the designed genome is
/// the optimum only on average. `cases` prices each evaluation like a campaign over that many cases.
pub fn simulate(
    designed: &Genome,
    cave: &Genome,
    niche: &Niche,
    viable: &impl Viability,
    spec: SimSpec,
) -> Res<SimReport> {
    let SimSpec { seed, generations, n, cases, noise } = spec;
    if generations == 0 || generations > MAX_SIM_GENERATIONS || n == 0 || n > crate::budget::MAX_N {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "cave.simulate", "generations": generations, "n": n }),
        ));
    }
    let noise = if noise.is_finite() { noise.clamp(0.0, 4.0) } else { 0.0 };
    let mut rng = Rng::new(seed ^ 0xC0FF_EE00_D15E_A5E5);
    let mut draw = |z: &Genome| {
        let u = (rng.step() >> 11) as f64 / (1u64 << 53) as f64;
        -(distance(z, designed).total as f64) + noise * (2.0 * u - 1.0)
    };
    let mut champion = Variant::genesis(cave.clone());
    let mut champ_score = draw(&champion.z);
    let mut runs = cases;
    let mut found_at = (champion.z == *designed).then_some(0);
    let mut tried: BTreeSet<String> = BTreeSet::new();
    let mut done = 0;
    for g in 1..=generations {
        if found_at.is_some() {
            break;
        }
        done = g;
        let kids = {
            let fresh = |z: &Genome| viable(z) && !tried.contains(&z.hash());
            let gseed = seed.wrapping_add(g as u64);
            match brood(&champion, None, niche, gseed, n, &fresh) {
                Ok(kids) => kids,
                Err(f) if f.code == Code::Viable => match brood(&champion, None, niche, gseed, 1, &fresh) {
                    Ok(kids) => kids,
                    // Every reachable child was already tried: the search is exhausted.
                    Err(_) => break,
                },
                Err(f) => return Err(f),
            }
        };
        for kid in kids {
            tried.insert(kid.h.clone());
            runs += cases;
            let s = draw(&kid.z);
            if s > champ_score {
                champ_score = s;
                champion = kid;
            }
        }
        if champion.z == *designed {
            found_at = Some(g);
        }
    }
    Ok(SimReport {
        generations: done,
        found_at,
        runs,
        final_distance: distance(&champion.z, designed),
    })
}
