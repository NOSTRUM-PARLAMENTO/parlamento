//! Oráculo de `darwin-core` v3:
//! 1. Hash de genoma (`serde_json::to_writer` en streaming a SHA-256) frente a la copia literal v2
//!    (`serde_json::to_vec`) sobre 250 000 genomas adversarios (`f64` en todos los bordes IEEE-754,
//!    strings con controles, escapes, comillas, Unicode, emojis, claves vacías y genomas > 1 KiB).
//!    El serializador canónico manual se retiró en `Plan 042` XL-09 (solo aportaba 4,2 %).
//! 2. Diferencial de la traza completa de MAP-Elites y su bucle evolutivo frente a la copia literal
//!    de la implementación v2 (`tests/oracle/base_archive.rs`) con semillas y mundos aleatorios.
#![forbid(unsafe_code)]

#[path = "oracle/base_archive.rs"]
mod oracle;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use darwin_core::archive::{ArchiveSummary, Elite, MapElitesArchive};
use darwin_core::fitness::Fitness;
use darwin_core::genome::{Genome, Niche, Seat};
use darwin_core::genome_v2::{
    AgentGenome, ColosseumGenome, CritiqueMode, DebateFormat, MetaLocus, RubricWeights,
};
use darwin_core::mutate::{brood, cross, mutate, Op, Rng, Variant};
use darwin_core::Res;
use sha2::{Digest, Sha256};

const ADVERSARIAL_JSON_CASES: usize = 250_000;

struct Xs(u64);

impl Xs {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, k: usize) -> usize {
        (self.next() % k.max(1) as u64) as usize
    }
}

fn build_float_pool() -> Vec<f64> {
    let mut out = vec![
        0.0_f64,
        -0.0_f64,
        1.0,
        -1.0,
        f64::MIN_POSITIVE,
        -f64::MIN_POSITIVE,
        f64::MAX,
        f64::MIN,
        f64::EPSILON,
        1.0 - f64::EPSILON,
        1.0 + f64::EPSILON,
        f64::NAN,
        -f64::NAN,
        f64::from_bits(0x7ff8_0000_0000_dead),
        f64::from_bits(0x7ff0_0000_0000_0001),
        f64::INFINITY,
        f64::NEG_INFINITY,
        // Subnormals: smallest, mid, largest (positive and negative).
        f64::from_bits(1),
        f64::from_bits(2),
        f64::from_bits(0x0000_0000_ffff_ffff),
        f64::from_bits(0x000f_ffff_ffff_ffff),
        f64::from_bits(0x8000_0000_0000_0001),
        f64::from_bits(0x800f_ffff_ffff_ffff),
        // Large exact integers and exponent notation switch boundaries in ryu/zmij.
        ((1u64 << 53) - 1) as f64,
        (1u64 << 53) as f64,
        ((1u64 << 53) + 2) as f64,
        (u64::MAX) as f64,
        -(u64::MAX as f64),
        (i64::MIN) as f64,
        1e-5,
        1e-6,
        1e-7,
        1e15,
        1e16,
        1e19,
        1e20,
        1e21,
        1e100,
        -1e100,
        1e-300,
        -1e-300,
    ];
    // Every 2-decimal fast-path candidate in [0.00, 1.05] plus its 1-ULP neighbors and negation.
    for c in 0..=105u32 {
        let v = (c as f64) / 100.0;
        out.push(v);
        out.push(-v);
        let bits = v.to_bits();
        if bits > 0 {
            out.push(f64::from_bits(bits - 1));
        }
        out.push(f64::from_bits(bits + 1));
    }
    out
}

fn draw_float(rng: &mut Xs, pool: &[f64]) -> f64 {
    match rng.below(5) {
        0..=2 => pool[rng.below(pool.len())],
        3 => {
            // Random subnormal (positive or negative).
            let sign = (rng.next() & 1) << 63;
            let mant = (rng.next() & 0x000f_ffff_ffff_ffff).max(1);
            f64::from_bits(sign | mant)
        }
        _ => f64::from_bits(rng.next()),
    }
}

fn build_string_fragments() -> Vec<String> {
    let mut frags: Vec<String> = vec![
        String::new(),
        "\"\"".into(),
        "\"".into(),
        "\\".into(),
        "\\\\".into(),
        "\\\"".into(),
        "/".into(),
        "//".into(),
        "\\/".into(),
        "\x08\x0c\n\r\t".into(),
        "\x7f".into(),
        "\\u0000".into(),
        "\\ud800".into(),
        "\\udfff".into(),
        "\\ud83d\\ude80".into(),
        "ñéßüø".into(),
        "中文テスト".into(),
        "\u{0080}\u{07ff}\u{0800}".into(),
        "\u{200b}\u{200c}\u{200d}".into(),
        "\u{2028}\u{2029}\u{feff}\u{fffd}\u{ffff}".into(),
        "\u{10000}\u{10ffff}".into(),
        "🦀🧬🚀".into(),
        "👨‍👩‍👧‍👦🏳️‍🌈".into(),
        "lower_house".into(),
        "senate".into(),
    ];

    // All 32 ASCII control bytes 0x00..=0x1f individually.
    for b in 0x00u8..=0x1f {
        frags.push(String::from(b as char));
    }

    // Surrogate code point range via `char::from_u32` and `String::from_utf16_lossy`:
    // Rust `char` forbids `0xD800..=0xDFFF` (`None`) and admits the exact boundary scalar values
    // `U+D7FF` and `U+E000`, while UTF-16 unpaired surrogates decode to `U+FFFD` and pairs to emojis.
    for cp in 0xD7FDu32..=0xD802 {
        match char::from_u32(cp) {
            Some(ch) => {
                assert!(!(0xD800..=0xDFFF).contains(&cp));
                frags.push(ch.to_string());
            }
            None => {
                assert!((0xD800..=0xDFFF).contains(&cp));
                frags.push(char::REPLACEMENT_CHARACTER.to_string());
            }
        }
    }
    for cp in 0xDFFDu32..=0xE002 {
        match char::from_u32(cp) {
            Some(ch) => {
                assert!(!(0xD800..=0xDFFF).contains(&cp));
                frags.push(ch.to_string());
            }
            None => {
                assert!((0xD800..=0xDFFF).contains(&cp));
                frags.push(char::REPLACEMENT_CHARACTER.to_string());
            }
        }
    }
    frags.push(String::from_utf16_lossy(&[0xD800]));
    frags.push(String::from_utf16_lossy(&[0xDFFF]));
    frags.push(String::from_utf16_lossy(&[0xD800, b'x' as u16, 0xDC00]));
    frags.push(String::from_utf16_lossy(&[0xD83E, 0xDD80]));

    frags
}

fn draw_str(rng: &mut Xs, frags: &[String], max_parts: usize) -> String {
    let parts = rng.below(max_parts + 1);
    if parts == 0 {
        return String::new();
    }
    let mut s = String::new();
    for _ in 0..parts {
        s.push_str(&frags[rng.below(frags.len())]);
    }
    s
}

fn draw_u8_edge(rng: &mut Xs) -> u8 {
    const EDGES: [u8; 11] = [0, 1, 2, 9, 10, 11, 25, 99, 100, 199, 255];
    if rng.below(2) == 0 {
        EDGES[rng.below(EDGES.len())]
    } else {
        (rng.next() & 0xff) as u8
    }
}

#[test]
fn genome_hash_matches_literal_v2_on_250k_adversarial_genomes() {
    let floats = build_float_pool();
    let frags = build_string_fragments();
    let mut rng = Xs(0xD1B5_4A32_D192_ED03);

    let mut saw_empty_seat_key = false;
    let mut saw_empty_expr_key = false;
    let mut saw_non_finite_float = false;
    let mut saw_neg_zero = false;
    let mut saw_subnormal = false;
    let mut saw_large_genome = false;

    for case in 0..ADVERSARIAL_JSON_CASES {
        let mut seats = BTreeMap::new();
        let n_seats = rng.below(5);
        for i in 0..n_seats {
            let key = if i == 0 && rng.below(6) == 0 {
                saw_empty_seat_key = true;
                String::new()
            } else {
                draw_str(&mut rng, &frags, 4)
            };
            seats.insert(
                key,
                Seat {
                    harness: draw_str(&mut rng, &frags, 4),
                    model: draw_str(&mut rng, &frags, 4),
                    family: draw_str(&mut rng, &frags, 4),
                },
            );
        }

        let mut expr = BTreeMap::new();
        let n_skills = rng.below(5);
        for i in 0..n_skills {
            let key = if i == 0 && rng.below(6) == 0 {
                saw_empty_expr_key = true;
                String::new()
            } else {
                draw_str(&mut rng, &frags, 4)
            };
            let mut set = BTreeSet::new();
            for _ in 0..rng.below(4) {
                set.insert(draw_str(&mut rng, &frags, 4));
            }
            expr.insert(key, set);
        }

        // Periodically force large payloads (> 1 KiB) to exercise long streaming writes.
        if case % 256 == 0 {
            let pad_len = 900 + (case / 256) % 300;
            let mut big = "🦀\"\\\n\t\x00\u{d7ff}\u{e000}".repeat(pad_len / 16 + 1);
            big.truncate(big.floor_char_boundary(pad_len.min(big.len())));
            seats.insert(
                "spill_key".into(),
                Seat {
                    harness: big,
                    model: draw_str(&mut rng, &frags, 6),
                    family: String::new(),
                },
            );
        }

        let colosseum = if rng.below(4) != 0 {
            Some(ColosseumGenome {
                format: DebateFormat::ALL[rng.below(DebateFormat::ALL.len())],
                rounds: draw_u8_edge(&mut rng),
                rubric: RubricWeights {
                    evidence: draw_u8_edge(&mut rng),
                    feasibility: draw_u8_edge(&mut rng),
                    risk: draw_u8_edge(&mut rng),
                    reversibility: draw_u8_edge(&mut rng),
                },
                critique: CritiqueMode::ALL[rng.below(CritiqueMode::ALL.len())],
                blind_judge: rng.below(2) == 1,
                judge_margin_flip: draw_u8_edge(&mut rng),
            })
        } else {
            None
        };

        let meta = if rng.below(5) != 0 {
            let ep = draw_float(&mut rng, &floats);
            let xr = draw_float(&mut rng, &floats);
            let cr = draw_float(&mut rng, &floats);
            for v in [ep, xr, cr] {
                if !v.is_finite() {
                    saw_non_finite_float = true;
                }
                if v.to_bits() == (-0.0_f64).to_bits() {
                    saw_neg_zero = true;
                }
                if v != 0.0 && v.abs() < f64::MIN_POSITIVE {
                    saw_subnormal = true;
                }
            }
            Some(MetaLocus {
                epsilon: ep,
                cross_rate: xr,
                colosseum_rate: cr,
                step_scale: draw_u8_edge(&mut rng),
            })
        } else {
            None
        };

        let ag = AgentGenome {
            seats,
            expr,
            colosseum,
            meta,
        };

        if serde_json::to_vec(&ag).expect("serde_json AgentGenome").len() > 1024 {
            saw_large_genome = true;
        }
        // Hash differential on every case (250k AgentGenome + 250k Genome) against literal v2.
        let v1 = ag.to_v1();
        assert_eq!(ag.hash(), oracle::hash_agent_genome(&ag), "AgentGenome hash {case}");
        assert_eq!(v1.hash(), oracle::hash_genome(&v1), "Genome hash {case}");
    }

    assert!(saw_empty_seat_key && saw_empty_expr_key);
    assert!(saw_non_finite_float && saw_neg_zero && saw_subnormal && saw_large_genome);
}

// ---- Full evolutionary & MAP-Elites differential trace against literal v2 ----

trait Engine {
    fn hash(g: &AgentGenome) -> String;
    fn mutate_v2(g: &AgentGenome, niche: &Niche, rng: &mut Rng) -> Option<AgentGenome>;
    fn cross_v2(a: &AgentGenome, b: &AgentGenome, rng: &mut Rng) -> Option<AgentGenome>;
    type Archive;
    fn new_archive() -> Self::Archive;
    fn replay_map(ar: &Self::Archive) -> &BTreeMap<usize, Elite>;
    fn behavioral_map(ar: &Self::Archive) -> &BTreeMap<usize, Elite>;
    fn pick_parent<'a>(ar: &'a Self::Archive, m: &MetaLocus, rng: &mut Rng) -> Option<&'a Elite>;
    fn insert_replay(
        ar: &mut Self::Archive,
        g: AgentGenome,
        f: Fitness,
        p: Option<String>,
    ) -> bool;
    fn insert_behavioral(
        ar: &mut Self::Archive,
        g: AgentGenome,
        f: Fitness,
        p: Option<String>,
    ) -> bool;
    fn pareto_frontier(ar: &Self::Archive, target: usize) -> Vec<&Elite>;
    fn summary(ar: &Self::Archive) -> ArchiveSummary;
    fn genesis(z: Genome) -> Variant;
    fn mutate_v1(
        parent: &Variant,
        niche: &Niche,
        rng: &mut Rng,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Variant>;
    fn cross_v1(
        a: &Variant,
        b: &Variant,
        rng: &mut Rng,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Variant>;
    fn brood(
        parent: &Variant,
        mate: Option<&Variant>,
        niche: &Niche,
        seed: u64,
        n: usize,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Vec<Variant>>;
}

struct UpstreamV3;

impl Engine for UpstreamV3 {
    fn hash(g: &AgentGenome) -> String {
        g.hash()
    }
    fn mutate_v2(g: &AgentGenome, niche: &Niche, rng: &mut Rng) -> Option<AgentGenome> {
        g.mutate_v2(niche, rng)
    }
    fn cross_v2(a: &AgentGenome, b: &AgentGenome, rng: &mut Rng) -> Option<AgentGenome> {
        a.cross_v2(b, rng)
    }
    type Archive = MapElitesArchive;
    fn new_archive() -> Self::Archive {
        MapElitesArchive::new()
    }
    fn replay_map(ar: &Self::Archive) -> &BTreeMap<usize, Elite> {
        &ar.replay
    }
    fn behavioral_map(ar: &Self::Archive) -> &BTreeMap<usize, Elite> {
        &ar.behavioral
    }
    fn pick_parent<'a>(ar: &'a Self::Archive, m: &MetaLocus, rng: &mut Rng) -> Option<&'a Elite> {
        ar.pick_parent(m, rng)
    }
    fn insert_replay(
        ar: &mut Self::Archive,
        g: AgentGenome,
        f: Fitness,
        p: Option<String>,
    ) -> bool {
        ar.insert_replay_with_parent(g, f, p)
    }
    fn insert_behavioral(
        ar: &mut Self::Archive,
        g: AgentGenome,
        f: Fitness,
        p: Option<String>,
    ) -> bool {
        ar.insert_behavioral_with_parent(g, f, p)
    }
    fn pareto_frontier(ar: &Self::Archive, target: usize) -> Vec<&Elite> {
        ar.pareto_frontier(target)
    }
    fn summary(ar: &Self::Archive) -> ArchiveSummary {
        ar.summary()
    }
    fn genesis(z: Genome) -> Variant {
        Variant::genesis(z)
    }
    fn mutate_v1(
        parent: &Variant,
        niche: &Niche,
        rng: &mut Rng,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Variant> {
        mutate(parent, niche, rng, viable)
    }
    fn cross_v1(
        a: &Variant,
        b: &Variant,
        rng: &mut Rng,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Variant> {
        cross(a, b, rng, viable)
    }
    fn brood(
        parent: &Variant,
        mate: Option<&Variant>,
        niche: &Niche,
        seed: u64,
        n: usize,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Vec<Variant>> {
        brood(parent, mate, niche, seed, n, viable)
    }
}

struct LiteralV2;

impl Engine for LiteralV2 {
    fn hash(g: &AgentGenome) -> String {
        oracle::hash_agent_genome(g)
    }
    fn mutate_v2(g: &AgentGenome, niche: &Niche, rng: &mut Rng) -> Option<AgentGenome> {
        oracle::mutate_v2(g, niche, rng)
    }
    fn cross_v2(a: &AgentGenome, b: &AgentGenome, rng: &mut Rng) -> Option<AgentGenome> {
        oracle::cross_v2(a, b, rng)
    }
    type Archive = oracle::MapElitesArchive;
    fn new_archive() -> Self::Archive {
        oracle::MapElitesArchive::new()
    }
    fn replay_map(ar: &Self::Archive) -> &BTreeMap<usize, Elite> {
        &ar.replay
    }
    fn behavioral_map(ar: &Self::Archive) -> &BTreeMap<usize, Elite> {
        &ar.behavioral
    }
    fn pick_parent<'a>(ar: &'a Self::Archive, m: &MetaLocus, rng: &mut Rng) -> Option<&'a Elite> {
        ar.pick_parent(m, rng)
    }
    fn insert_replay(
        ar: &mut Self::Archive,
        g: AgentGenome,
        f: Fitness,
        p: Option<String>,
    ) -> bool {
        ar.insert_replay_with_parent(g, f, p)
    }
    fn insert_behavioral(
        ar: &mut Self::Archive,
        g: AgentGenome,
        f: Fitness,
        p: Option<String>,
    ) -> bool {
        ar.insert_behavioral_with_parent(g, f, p)
    }
    fn pareto_frontier(ar: &Self::Archive, target: usize) -> Vec<&Elite> {
        ar.pareto_frontier(target)
    }
    fn summary(ar: &Self::Archive) -> ArchiveSummary {
        ar.summary()
    }
    fn genesis(z: Genome) -> Variant {
        oracle::genesis(z)
    }
    fn mutate_v1(
        parent: &Variant,
        niche: &Niche,
        rng: &mut Rng,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Variant> {
        oracle::mutate(parent, niche, rng, viable)
    }
    fn cross_v1(
        a: &Variant,
        b: &Variant,
        rng: &mut Rng,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Variant> {
        oracle::cross(a, b, rng, viable)
    }
    fn brood(
        parent: &Variant,
        mate: Option<&Variant>,
        niche: &Niche,
        seed: u64,
        n: usize,
        viable: &impl Fn(&Genome) -> bool,
    ) -> Res<Vec<Variant>> {
        oracle::brood(parent, mate, niche, seed, n, viable)
    }
}

fn seat(h: &str, m: &str, f: &str) -> Seat {
    Seat {
        harness: h.into(),
        model: m.into(),
        family: f.into(),
    }
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn canonical_seed_world() -> (AgentGenome, Niche, MetaLocus) {
    let mut seats = BTreeMap::new();
    seats.insert("lower_house".into(), seat("ha", "m-a1", "fa"));
    seats.insert("senate".into(), seat("hb", "m-b1", "fb"));
    seats.insert("budget".into(), seat("hb", "m-b2", "fb"));
    seats.insert("president".into(), seat("hc", "m-c1", "fc"));
    let mut expr = BTreeMap::new();
    expr.insert("sk0".into(), set(&["senate"]));
    expr.insert("sk1".into(), set(&[]));
    expr.insert("sk2".into(), set(&["lower_house"]));
    expr.insert("sk3".into(), set(&[]));
    expr.insert("sk4".into(), set(&[]));
    let mut roles = BTreeMap::new();
    roles.insert("sk0".into(), set(&["senate", "president"]));
    roles.insert("sk1".into(), set(&["lower_house", "senate", "president"]));
    roles.insert("sk2".into(), set(&["lower_house"]));
    roles.insert("sk3".into(), set(&["lower_house", "senate"]));
    roles.insert("sk4".into(), set(&["budget", "president"]));
    (
        AgentGenome {
            seats,
            expr,
            colosseum: None,
            meta: None,
        },
        Niche { roles },
        MetaLocus::default(),
    )
}

fn random_world(seed: u64) -> (AgentGenome, Niche, MetaLocus) {
    let mut rng = Xs(seed ^ 0xA5A5_5A5A_F0F0_0F0F);
    let mut seats = BTreeMap::new();
    seats.insert(
        "lower_house".into(),
        seat("ha", &format!("m-a{}", rng.below(4)), "fa"),
    );
    seats.insert(
        "senate".into(),
        seat("hb", &format!("m-b{}", rng.below(4)), "fb"),
    );
    seats.insert(
        "budget".into(),
        seat("hb", &format!("m-b{}", rng.below(4)), "fb"),
    );
    seats.insert(
        "president".into(),
        seat("hc", &format!("m-c{}", rng.below(4)), "fc"),
    );
    // Occasionally add extra custom loci (including >64 skills to exercise `CoinBits` spill).
    let n_skills = if seed % 17 == 0 {
        70
    } else {
        rng.below(10)
    };
    let chambers = ["lower_house", "senate", "budget", "president"];
    let mut expr = BTreeMap::new();
    let mut roles = BTreeMap::new();
    for i in 0..n_skills {
        let sk = format!("sk_{i}_\"ñ🦀");
        let mut rset = BTreeSet::new();
        let mut eset = BTreeSet::new();
        for ch in chambers {
            if rng.below(2) == 1 {
                rset.insert(ch.to_string());
                if rng.below(2) == 1 {
                    eset.insert(ch.to_string());
                }
            }
        }
        roles.insert(sk.clone(), rset);
        if rng.below(4) != 0 {
            expr.insert(sk, eset);
        }
    }

    let g_meta = match rng.below(3) {
        0 => None,
        1 => Some(MetaLocus {
            epsilon: 0.15 + (rng.below(8) as f64) * 0.05,
            cross_rate: 0.35,
            colosseum_rate: 0.50,
            step_scale: 1,
        }),
        _ => Some(MetaLocus {
            epsilon: 0.25,
            cross_rate: 0.45,
            colosseum_rate: 0.40,
            step_scale: 2,
        }),
    };
    let query_eps = match rng.below(6) {
        0 => f64::NAN,
        1 => f64::NEG_INFINITY,
        2 => 0.0,
        3 => 1.0,
        _ => 0.25,
    };
    let query_meta = MetaLocus {
        epsilon: query_eps,
        cross_rate: 0.30,
        colosseum_rate: 0.50,
        step_scale: 1,
    };
    (
        AgentGenome {
            seats,
            expr,
            colosseum: if rng.below(2) == 0 {
                None
            } else {
                Some(ColosseumGenome::default())
            },
            meta: g_meta,
        },
        Niche { roles },
        query_meta,
    )
}

fn hexbyte(h: &str, i: usize) -> u8 {
    u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap_or(0)
}

fn synthetic_fit(h: &str, beh: bool, edge_ties: bool) -> Fitness {
    let x = |i| hexbyte(h, i) as f64 / 255.0;
    let ef = if edge_ties {
        match hexbyte(h, 1) % 6 {
            0 => 0.0,
            1 => -0.0,
            2 => 0.5,
            3 => f64::NAN,
            4 => f64::INFINITY,
            _ => x(1),
        }
    } else {
        x(1)
    };
    Fitness {
        h: h.to_string(),
        el: hexbyte(h, 0) % 8 != 0,
        has_behavioral: beh,
        a: if beh { x(3) } else { 0.0 },
        cov: x(2),
        w: if beh { x(4) } else { 0.0 },
        ef,
        amp: 0.0,
        tok: hexbyte(h, 5) as f64 * 100.0,
        n: 5,
    }
}

fn op_str(op: &Op) -> String {
    match op {
        Op::Flip { s, c } => format!("f/{s}/{c}"),
        Op::Swap { a, b } => format!("s/{a}/{b}"),
        Op::Cross { w } => format!("x/{w}"),
    }
}

fn dump_map(out: &mut String, tag: &str, map: &BTreeMap<usize, Elite>) {
    for (cell, e) in map {
        let c = e.coord.0;
        let _ = writeln!(
            out,
            "{tag} {cell} {} {} {},{},{},{} {} {:016x} {:016x}",
            e.h,
            e.parent_id.as_deref().unwrap_or("-"),
            c[0],
            c[1],
            c[2],
            c[3],
            e.f.el as u8,
            e.f.ef.to_bits(),
            e.f.a.to_bits()
        );
    }
}

fn run_trace<E: Engine>(
    world: &(AgentGenome, Niche, MetaLocus),
    gens: usize,
    gen_size: usize,
    seed: u64,
    edge_ties: bool,
) -> String {
    let (g0, niche, meta) = (world.0.clone(), &world.1, world.2);
    let h0 = E::hash(&g0);
    let mut archive = E::new_archive();
    let mut out = String::with_capacity(gens * gen_size * 48);
    E::insert_replay(&mut archive, g0.clone(), synthetic_fit(&h0, false, edge_ties), None);
    let viable = |g: &Genome| match (g.seats.get("lower_house"), g.seats.get("senate")) {
        (Some(a), Some(b)) => a.family != b.family,
        _ => false,
    };
    let mut rng = Rng::new(seed);
    for gen in 0..gens {
        for _ in 0..gen_size {
            let (parent, parent_h) = match E::pick_parent(&archive, &meta, &mut rng) {
                Some(e) => (e.z.clone(), e.h.clone()),
                None => (g0.clone(), h0.clone()),
            };
            let cross_roll = (rng.below(100) as f64) / 100.0;
            let cand = if cross_roll < meta.cross_rate && E::replay_map(&archive).len() >= 2 {
                E::pick_parent(&archive, &meta, &mut rng)
                    .and_then(|mate| E::cross_v2(&parent, &mate.z, &mut rng))
                    .or_else(|| E::mutate_v2(&parent, niche, &mut rng))
            } else {
                E::mutate_v2(&parent, niche, &mut rng)
            };
            match cand {
                Some(child) => {
                    let h = E::hash(&child);
                    let f = synthetic_fit(&h, false, edge_ties);
                    let ins = E::insert_replay(&mut archive, child, f, Some(parent_h.clone()));
                    let _ = writeln!(out, "P {gen} {h} {parent_h} {}", ins as u8);
                }
                None => {
                    let _ = writeln!(out, "P {gen} -");
                }
            }
        }
        if edge_ties {
            for target in 0..=7 {
                let pf: Vec<String> = E::pareto_frontier(&archive, target)
                    .into_iter()
                    .map(|e| format!("{}:{}", e.cell, e.h))
                    .collect();
                let _ = writeln!(out, "F {gen} {target} {}", pf.join(","));
            }
        }
        let s = E::summary(&archive);
        let cells: Vec<String> = s.frontier_cells.iter().map(usize::to_string).collect();
        let _ = writeln!(
            out,
            "S {gen} {} {} {} {} {:016x} {:016x}",
            s.replay_filled,
            s.replay_eligible,
            s.behavioral_filled,
            cells.join(","),
            s.qd_score.to_bits(),
            s.coverage.to_bits()
        );
        if gen % 8 == 7 {
            for &cell in &s.frontier_cells {
                let e = &E::replay_map(&archive)[&cell];
                let (z, h, pid) = (e.z.clone(), e.h.clone(), e.parent_id.clone());
                let ins = E::insert_behavioral(
                    &mut archive,
                    z,
                    synthetic_fit(&h, true, edge_ties),
                    pid,
                );
                let _ = writeln!(out, "B {gen} {cell} {}", ins as u8);
            }
        }
        let best = match s.frontier_cells.first() {
            Some(c) => &E::replay_map(&archive)[c],
            None => E::replay_map(&archive).values().next().expect("seeded"),
        };
        let parent = E::genesis(best.z.to_v1());
        let mate = s
            .frontier_cells
            .get(1)
            .map(|c| E::genesis(E::replay_map(&archive)[c].z.to_v1()));
        if edge_ties {
            let m1 = E::mutate_v1(&parent, niche, &mut rng, &viable).ok().map(|v| v.h);
            let c1 = mate
                .as_ref()
                .and_then(|m| E::cross_v1(&parent, m, &mut rng, &viable).ok().map(|v| v.h));
            let _ = writeln!(out, "M1 {gen} {m1:?} {c1:?}");
        }
        match E::brood(&parent, mate.as_ref(), niche, seed ^ gen as u64, 3, &viable) {
            Ok(kids) => {
                for k in &kids {
                    let ops: Vec<String> = k.o.iter().map(op_str).collect();
                    let _ = writeln!(
                        out,
                        "V {gen} {}:{}:{}:{}",
                        k.h,
                        k.p.join(","),
                        k.g,
                        ops.join(",")
                    );
                }
            }
            Err(_) => {
                let _ = writeln!(out, "V {gen} E");
            }
        }
    }
    dump_map(&mut out, "R", E::replay_map(&archive));
    dump_map(&mut out, "H", E::behavioral_map(&archive));
    let _ = writeln!(out, "Z {}", rng.step());
    out
}

fn sha256_prefix16(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(16);
    for &b in &digest[..8] {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[test]
fn full_archive_trace_matches_literal_v2_oracle_and_golden_digests() {
    let canonical = canonical_seed_world();

    // 1. Golden lab traces from V3.md: (40, 42) and (200, 1337).
    for (gens, seed, expected_sha16) in [
        (40usize, 42u64, "5b52388b7e4214cc"),
        (200usize, 1337u64, "b7a4b95fd2abb068"),
    ] {
        let got = run_trace::<UpstreamV3>(&canonical, gens, 64, seed, false);
        let want = run_trace::<LiteralV2>(&canonical, gens, 64, seed, false);
        assert_eq!(got, want, "golden trace mismatch on ({gens}, {seed})");
        assert_eq!(
            sha256_prefix16(got.as_bytes()),
            expected_sha16,
            "golden sha256 prefix mismatch on ({gens}, {seed})"
        );
    }

    // 2. Random seeds and randomized worlds (ties, -0.0, NaN, step_scale=2, >64 skills).
    // `RANDOM40_FROM_MAIN` is the digest of these 40 traces produced by `main` (`dd87b65`) with
    // its own archive code: it pins the reference independently of the shared helpers that the
    // literal v2 copy reuses. Dropping the `complexity_cost` tie-break changes it.
    const RANDOM40_FROM_MAIN: &str = "2c905528265da67d";
    let mut all = String::new();
    let mut seed_rng = Xs(0x9E37_79B9_7F4A_7C15);
    for round in 0..40u64 {
        let seed = seed_rng.next();
        let world = if round % 4 == 0 {
            canonical.clone()
        } else {
            random_world(seed)
        };
        let gens = 20 + (round as usize % 16);
        let got = run_trace::<UpstreamV3>(&world, gens, 24, seed, true);
        let want = run_trace::<LiteralV2>(&world, gens, 24, seed, true);
        assert_eq!(got, want, "differential trace mismatch at round {round} (seed={seed:#x})");
        all.push_str(&got);
    }
    assert_eq!(sha256_prefix16(all.as_bytes()), RANDOM40_FROM_MAIN);
}
