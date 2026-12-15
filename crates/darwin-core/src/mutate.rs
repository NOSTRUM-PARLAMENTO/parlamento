use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::genome::{Genome, Niche, LOCI};
use crate::{Code, Fault, Res};

const ATTEMPTS: usize = 64;

/// SplitMix64: same seed, same offspring, on any machine.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn step(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: usize) -> usize {
        (self.step() % bound.max(1) as u64) as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum Op {
    #[serde(rename = "flip")]
    Flip { s: String, c: String },
    #[serde(rename = "swap")]
    Swap { a: String, b: String },
    #[serde(rename = "cross")]
    Cross { w: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    pub h: String,
    pub p: Vec<String>,
    pub g: u32,
    pub o: Vec<Op>,
    pub z: Genome,
}

impl Variant {
    pub fn genesis(z: Genome) -> Self {
        Self {
            h: z.hash(),
            p: Vec::new(),
            g: 0,
            o: Vec::new(),
            z,
        }
    }
}

pub trait Viability: Fn(&Genome) -> bool {}
impl<F: Fn(&Genome) -> bool> Viability for F {}

fn point(z: &Genome, niche: &Niche, rng: &mut Rng) -> Option<(Genome, Op)> {
    let flips: Vec<(&String, &String)> = niche
        .roles
        .iter()
        .flat_map(|(skill, roles)| roles.iter().map(move |chamber| (skill, chamber)))
        .collect();
    let mut child = z.clone();
    if !flips.is_empty() && rng.below(3) < 2 {
        let (skill, chamber) = flips[rng.below(flips.len())];
        let set = child.expr.entry(skill.clone()).or_default();
        if !set.remove(chamber) {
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
    if a == b {
        return None;
    }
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

/// One point mutation that yields a viable genome different from its parent.
pub fn mutate(
    parent: &Variant,
    niche: &Niche,
    rng: &mut Rng,
    viable: &impl Viability,
) -> Res<Variant> {
    for _ in 0..ATTEMPTS {
        let Some((z, op)) = point(&parent.z, niche, rng) else {
            continue;
        };
        let h = z.hash();
        if h != parent.h && viable(&z) {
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

/// Uniform crossover per locus between two living variants.
pub fn cross(a: &Variant, b: &Variant, rng: &mut Rng, viable: &impl Viability) -> Res<Variant> {
    for _ in 0..ATTEMPTS {
        let mut z = a.z.clone();
        for (locus, seat) in &b.z.seats {
            if rng.below(2) == 1 {
                z.seats.insert(locus.clone(), seat.clone());
            }
        }
        for (skill, set) in &b.z.expr {
            if rng.below(2) == 1 {
                z.expr.insert(skill.clone(), set.clone());
            }
        }
        let h = z.hash();
        if h != a.h && h != b.h && viable(&z) {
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

/// `n` distinct offspring. With a mate, the first child is a crossover.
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
