use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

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

#[inline]
pub(crate) fn flips_count(niche: &Niche) -> usize {
    niche.roles.values().map(BTreeSet::len).sum()
}

#[inline]
pub(crate) fn nth_flip(niche: &Niche, mut idx: usize) -> Option<(&String, &String)> {
    for (skill, roles) in &niche.roles {
        let len = roles.len();
        if idx < len {
            return roles.iter().nth(idx).map(|ch| (skill, ch));
        }
        idx -= len;
    }
    None
}

/// Draws `n` independent coin flips (`rng.below(2) == 1`) into a stack bitmask
/// when `n <= 64`, avoiding heap allocation.
pub(crate) struct CoinBits {
    mask: u64,
    extra: Option<Vec<bool>>,
}

impl CoinBits {
    #[inline]
    pub(crate) fn draw(n: usize, rng: &mut Rng) -> Self {
        if n <= 64 {
            let mut mask = 0u64;
            for i in 0..n {
                if rng.below(2) == 1 {
                    mask |= 1u64 << i;
                }
            }
            Self { mask, extra: None }
        } else {
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(rng.below(2) == 1);
            }
            Self {
                mask: 0,
                extra: Some(v),
            }
        }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> bool {
        match &self.extra {
            None => ((self.mask >> i) & 1) != 0,
            Some(v) => v[i],
        }
    }
}

/// Checks whether merging `this` with selected entries from `other` (per `bits`)
/// differs from `this` and from `other` without cloning any map or `String`.
pub(crate) fn merged_differs<V: PartialEq>(
    this: &BTreeMap<String, V>,
    other: &BTreeMap<String, V>,
    bits: &CoinBits,
) -> (bool, bool) {
    let mut diff_this = false;
    let mut diff_other = false;

    if this.len() > other.len() {
        diff_other = true;
    } else {
        for k in this.keys() {
            if !other.contains_key(k) {
                diff_other = true;
                break;
            }
        }
    }

    for (idx, (k, ov)) in other.iter().enumerate() {
        let take_other = bits.get(idx);
        let tv = this.get(k);
        if take_other {
            if tv != Some(ov) {
                diff_this = true;
            }
        } else if tv != Some(ov) {
            diff_other = true;
        }
        if diff_this && diff_other {
            break;
        }
    }
    (diff_this, diff_other)
}

/// Builds the merged `BTreeMap` in a single sorted pass with 0 overwrites and 0 wasted clones.
pub(crate) fn build_merged<V: Clone>(
    this: &BTreeMap<String, V>,
    other: &BTreeMap<String, V>,
    bits: &CoinBits,
) -> BTreeMap<String, V> {
    let mut out = BTreeMap::new();
    let mut it_a = this.iter().peekable();
    let mut it_b = other.iter().enumerate().peekable();

    loop {
        match (it_a.peek(), it_b.peek()) {
            (Some(&(ka, va)), Some(&(idx, (kb, vb)))) => match ka.cmp(kb) {
                Ordering::Less => {
                    out.insert(ka.clone(), va.clone());
                    it_a.next();
                }
                Ordering::Greater => {
                    if bits.get(idx) {
                        out.insert(kb.clone(), vb.clone());
                    }
                    it_b.next();
                }
                Ordering::Equal => {
                    if bits.get(idx) {
                        out.insert(kb.clone(), vb.clone());
                    } else {
                        out.insert(ka.clone(), va.clone());
                    }
                    it_a.next();
                    it_b.next();
                }
            },
            (Some(&(ka, va)), None) => {
                out.insert(ka.clone(), va.clone());
                it_a.next();
            }
            (None, Some(&(idx, (kb, vb)))) => {
                if bits.get(idx) {
                    out.insert(kb.clone(), vb.clone());
                }
                it_b.next();
            }
            (None, None) => break,
        }
    }
    out
}

fn point(z: &Genome, niche: &Niche, total_flips: usize, rng: &mut Rng) -> Option<(Genome, Op)> {
    if total_flips > 0 && rng.below(3) < 2 {
        let (skill, chamber) = nth_flip(niche, rng.below(total_flips))?;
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
    let seat_b = std::mem::replace(child.seats.get_mut(b)?, seat_a);
    *child.seats.get_mut(a)? = seat_b;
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
    let total_flips = flips_count(niche);
    for _ in 0..ATTEMPTS {
        let Some((z, op)) = point(&parent.z, niche, total_flips, rng) else {
            continue;
        };
        if !viable(&z) || z == parent.z {
            continue;
        }
        let h = z.hash();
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

/// Uniform crossover per locus between two living variants.
pub fn cross(a: &Variant, b: &Variant, rng: &mut Rng, viable: &impl Viability) -> Res<Variant> {
    for _ in 0..ATTEMPTS {
        let seat_bits = CoinBits::draw(b.z.seats.len(), rng);
        let expr_bits = CoinBits::draw(b.z.expr.len(), rng);

        let (mut diff_a, mut diff_b) = merged_differs(&a.z.seats, &b.z.seats, &seat_bits);
        if !diff_a || !diff_b {
            let (da, db) = merged_differs(&a.z.expr, &b.z.expr, &expr_bits);
            diff_a |= da;
            diff_b |= db;
        }
        if !diff_a || !diff_b {
            continue;
        }
        let z = Genome {
            seats: build_merged(&a.z.seats, &b.z.seats, &seat_bits),
            expr: build_merged(&a.z.expr, &b.z.expr, &expr_bits),
        };
        if !viable(&z) {
            continue;
        }
        let h = z.hash();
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
    let mut out: Vec<Variant> = Vec::with_capacity(n);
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
