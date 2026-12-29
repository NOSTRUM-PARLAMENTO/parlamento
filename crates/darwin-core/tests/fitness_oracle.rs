//! Oráculo diferencial de `fitness` (`Plan 042`, prerrequisito para optimizar la puntuación):
//! `aggregate_by_case`, `score`, `consistency` y `compare_fitness` del crate frente a la copia literal
//! de `main` `dd87b65` (`tests/oracle/fitness_ref.rs`), bit a bit (`f64::to_bits`), sobre ≥100 000
//! conjuntos de runs adversarios: repeticiones por caso, `NaN`/`±Inf`/`-0.0`/subnormales en `cov`,
//! `tok` extremos, empates, replay y behavioral mezclados, varios hashes y conjuntos vacíos.
//! Los `Run` se construyen por serde y luego se mutan, así el oráculo sobrevive a campos nuevos.
#![forbid(unsafe_code)]

#[path = "oracle/fitness_ref.rs"]
mod reference;

use darwin_core::budget::Mode;
use darwin_core::fitness::{
    aggregate_by_case, compare_fitness, consistency, score, CaseAggregate, Fitness, Run,
};
use sha2::{Digest, Sha256};

/// Digest de la salida de referencia (semilla `0xF17_0038`, 100 000 conjuntos); fija la copia literal.
const REFERENCE_DIGEST: &str = "d2e632d9a4a9c82a";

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

    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
}

const FLOATS: [f64; 16] = [
    0.0,
    -0.0,
    1.0,
    0.5,
    0.25,
    1.0 / 3.0,
    0.1,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
    -1.0,
    2.0,
    f64::MIN_POSITIVE,
    f64::EPSILON,
    1.0 - f64::EPSILON,
    5e-324, // smallest subnormal, `f64::from_bits(1)`
];

const TOKS: [u64; 8] = [0, 1, 1000, 1000, 64_000, 1 << 53, (1 << 53) + 1, u64::MAX];
const AMPS: [u32; 5] = [0, 1, 1, 7, u32::MAX];
const HASHES: [&str; 4] = ["a", "b", "", "c"];
const CASES: [&str; 7] = ["c0", "c1", "c2", "c3", "c4", "c5", "c6"];

fn base_run() -> Run {
    serde_json::from_value(serde_json::json!({
        "h": "a", "m": "behavioral", "case": "c0", "hn": "claude", "pf": "min", "tok": 0, "ok": true
    }))
    .expect("minimal run deserializes")
}

fn random_run(rng: &mut Xs, hashes: usize) -> Run {
    let mut r = base_run();
    r.h = HASHES[rng.below(hashes)].to_string();
    r.m = if rng.chance(50) { Mode::Behavioral } else { Mode::Replay };
    r.case = CASES[rng.below(CASES.len())].to_string();
    r.tok = TOKS[rng.below(TOKS.len())];
    r.ok = rng.chance(70);
    r.win = rng.chance(40);
    r.gf = u32::from(rng.chance(5));
    r.rr = u32::from(rng.chance(5));
    r.ip = u32::from(rng.chance(5));
    r.cf = u32::from(rng.chance(5));
    r.cov = FLOATS[rng.below(FLOATS.len())];
    r.amp = AMPS[rng.below(AMPS.len())];
    r.rep = rng.below(4) as u32;
    r
}

fn random_runs(rng: &mut Xs) -> Vec<Run> {
    let hashes = 1 + rng.below(HASHES.len());
    let n = match rng.below(10) {
        0 => 0,
        1 => 1,
        2..=7 => 2 + rng.below(12),
        _ => 14 + rng.below(40),
    };
    (0..n).map(|_| random_run(rng, hashes)).collect()
}

/// La mitad de los pares usa un pool de 3 valores para forzar empates hasta el último criterio (`amp`).
fn random_fitness(rng: &mut Xs, tie_heavy: bool) -> Fitness {
    let f = |rng: &mut Xs| {
        if tie_heavy {
            [0.0, 1.0, -1.0][rng.below(3)]
        } else {
            FLOATS[rng.below(FLOATS.len())]
        }
    };
    Fitness {
        h: HASHES[rng.below(HASHES.len())].to_string(),
        el: rng.chance(50),
        has_behavioral: rng.chance(50),
        a: f(rng),
        cov: f(rng),
        w: f(rng),
        ef: f(rng),
        amp: f(rng),
        tok: f(rng),
        n: rng.below(6),
    }
}

fn fitness_bits(f: &Fitness, out: &mut Vec<u8>) {
    out.extend_from_slice(f.h.as_bytes());
    out.push(0xff);
    out.push(u8::from(f.el));
    out.push(u8::from(f.has_behavioral));
    for v in [f.a, f.cov, f.w, f.ef, f.amp, f.tok] {
        out.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    out.extend_from_slice(&(f.n as u64).to_le_bytes());
}

fn agg_bits(a: &CaseAggregate, out: &mut Vec<u8>) {
    out.extend_from_slice(a.h.as_bytes());
    out.push(0xff);
    out.push(u8::from(a.m == Mode::Behavioral));
    out.extend_from_slice(a.case.as_bytes());
    out.push(0xff);
    out.extend_from_slice(&(a.reps as u64).to_le_bytes());
    out.push(u8::from(a.el));
    out.push(u8::from(a.ok));
    for v in [a.ok_rate, a.win_rate, a.cov, a.amp, a.tok] {
        out.extend_from_slice(&v.to_bits().to_le_bytes());
    }
}

fn score_bits(fs: &[Fitness]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in fs {
        fitness_bits(f, &mut out);
    }
    out
}

fn aggs_bits(aggs: &[CaseAggregate]) -> Vec<u8> {
    let mut out = Vec::new();
    for a in aggs {
        agg_bits(a, &mut out);
    }
    out
}

fn consistency_repr(h: &str, runs: &[Run], reference: bool) -> String {
    let res = if reference {
        reference::consistency(h, runs)
    } else {
        consistency(h, runs)
    };
    match res {
        Ok(c) => format!("ok {} {} {} {:016x}", c.h, c.k, c.el, c.a.to_bits()),
        Err(e) => format!("err {}", e.to_json()),
    }
}

fn sha16(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn fitness_matches_plan038_reference_bit_for_bit() {
    let mut rng = Xs(0xF17_0038);
    let mut reference_trace = Vec::new();
    for i in 0..100_000 {
        let runs = random_runs(&mut rng);

        let want = reference::aggregate_by_case(&runs);
        let got = aggregate_by_case(&runs);
        assert_eq!(aggs_bits(&got), aggs_bits(&want), "aggregate_by_case diverge en #{i}: {runs:?}");

        let want = reference::score(&runs);
        let got = score(&runs);
        let want_bits = score_bits(&want);
        assert_eq!(score_bits(&got), want_bits, "score diverge en #{i}: {runs:?}");
        reference_trace.extend_from_slice(&want_bits);

        // consistency exige un único hash: se prueba sobre los runs del primer hash.
        if let Some(first) = runs.first() {
            let h = first.h.clone();
            let same: Vec<Run> = runs.iter().filter(|r| r.h == h).cloned().collect();
            assert_eq!(
                consistency_repr(&h, &same, false),
                consistency_repr(&h, &same, true),
                "consistency diverge en #{i}"
            );
            assert_eq!(
                consistency_repr("otro", &runs, false),
                consistency_repr("otro", &runs, true),
                "consistency (hash ajeno) diverge en #{i}"
            );
        }

        let tie_heavy = i % 2 == 0;
        let x = random_fitness(&mut rng, tie_heavy);
        let y = random_fitness(&mut rng, tie_heavy);
        assert_eq!(
            compare_fitness(&x, &y),
            reference::compare_fitness(&x, &y),
            "compare_fitness diverge en #{i}: {x:?} vs {y:?}"
        );
        assert_eq!(compare_fitness(&x, &x), reference::compare_fitness(&x, &x));
    }
    assert_eq!(sha16(&reference_trace), REFERENCE_DIGEST, "la copia de referencia cambió");
}
