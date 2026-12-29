//! Diferencial aleatorio con bordes: `darwin_core::surrogate` (v3) frente a la copia literal de v2
//! (`tests/oracle/surrogate_v2.rs`). Compara cada `f64` con `to_bits()` y cada error por código y datos.
#[path = "oracle/surrogate_v2.rs"]
mod oracle;

use std::collections::BTreeMap;

use darwin_core::budget::Mode;
use darwin_core::surrogate::{
    group_kfold_cv, group_kfold_cv_cultural, ContextualBandit, CvMetrics, FeatureRow,
    LinearStumpBaseline, Prediction, Surrogate, FEATURE_DIM,
};
use darwin_core::Res;

const CASES: u64 = 100_000;
const THREADS: u64 = 8;
const SEED: u64 = 0x5EED_0038_0009;

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }
    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
}

/// Bordes IEEE-754 y bordes de umbral del tocón (`0.25`, `0.5`, `0.75` y sus vecinos).
const EDGES: [f64; 24] = [
    0.0,
    -0.0,
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::MIN_POSITIVE,
    f64::MIN_POSITIVE / 2.0,
    5e-324,
    -5e-324,
    f64::MAX,
    f64::MIN,
    1e300,
    -1e300,
    0.25,
    0.249_999_999_999_999_97,
    0.250_000_000_000_000_06,
    0.5,
    0.499_999_999_999_999_94,
    0.500_000_000_000_000_1,
    0.75,
    0.749_999_999_999_999_9,
    1.0,
    -1.0,
    1.000_000_000_000_000_2,
];

fn edge_f64(rng: &mut Rng) -> f64 {
    match rng.below(4) {
        0 => EDGES[rng.below(EDGES.len() as u64) as usize],
        1 => f64::from_bits(rng.next()),
        2 => rng.unit() * 1.4 - 0.2,
        _ => rng.unit(),
    }
}

/// Elige un `f64` según el perfil de la columna: limpio, con bordes o constante.
fn col_f64(rng: &mut Rng, profile: u64, constant: f64) -> f64 {
    match profile {
        0 => rng.unit(),
        1 => edge_f64(rng),
        2 => constant,
        _ => {
            if rng.chance(8) {
                edge_f64(rng)
            } else {
                rng.unit()
            }
        }
    }
}

#[derive(Clone)]
struct Spec {
    case_id: String,
    generation: u32,
    operator: String,
    parent_count: usize,
    seat_diversity: f64,
    active_defaults: usize,
    risk_hint: f64,
    el: bool,
    a: f64,
    w: f64,
    cov: f64,
    tok: u64,
    guard_reject_count: u32,
    prior_death_rate: f64,
    source_repo_hash: Option<String>,
}

macro_rules! build_row {
    ($ty:path, $s:expr) => {{
        let s: &Spec = $s;
        $ty {
            agent: "oracle".to_string(),
            h: "h".to_string(),
            case_id: s.case_id.clone(),
            mode: Mode::Behavioral,
            generation: s.generation,
            operator: s.operator.clone(),
            parent_count: s.parent_count,
            seat_diversity: s.seat_diversity,
            active_defaults: s.active_defaults,
            risk_hint: s.risk_hint,
            el: s.el,
            a: s.a,
            w: s.w,
            cov: s.cov,
            tok: s.tok,
            guard_reject_count: s.guard_reject_count,
            reject_by_reason: BTreeMap::new(),
            prior_death_rate: s.prior_death_rate,
            source_repo_hash: s.source_repo_hash.clone(),
        }
    }};
}

const OPS: [&str; 7] = ["flip", "swap", "cross", "genesis", "unknown", "", "zeta"];

fn pick_n(rng: &mut Rng, case: u64) -> usize {
    match case % 1000 {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        // N grande: pocos casos para que el diferencial quepa en `cargo test` (perfil dev).
        4 => 2_000 + rng.below(3_000) as usize,
        _ if rng.chance(6) => rng.below(4) as usize,
        _ => rng.below(48) as usize,
    }
}

fn gen_rows(rng: &mut Rng, case: u64) -> Vec<Spec> {
    let n = pick_n(rng, case);
    // Perfiles por columna: 0 limpio, 1 bordes, 2 constante, 3 mezcla.
    let prof: Vec<u64> = (0..7).map(|_| rng.below(4)).collect();
    let consts: Vec<f64> = (0..7).map(|_| edge_f64(rng)).collect();
    let all_constant = rng.chance(20);
    let n_groups = match rng.below(5) {
        0 => 1,
        1 => 2,
        2 => 3,
        _ => 1 + rng.below(40),
    };
    // Etiquetas: equilibradas, todas eligibles, ninguna, o muy desbalanceadas.
    let el_mode = rng.below(5);
    let int_edge = rng.chance(10);
    let const_spec = gen_one(rng, &prof, &consts, n_groups, el_mode, int_edge);
    (0..n)
        .map(|_| {
            if all_constant {
                const_spec.clone()
            } else {
                gen_one(rng, &prof, &consts, n_groups, el_mode, int_edge)
            }
        })
        .collect()
}

fn gen_one(
    rng: &mut Rng,
    prof: &[u64],
    consts: &[f64],
    n_groups: u64,
    el_mode: u64,
    int_edge: bool,
) -> Spec {
    let el = match el_mode {
        0 => rng.chance(2),
        1 => true,
        2 => false,
        3 => rng.chance(50),
        _ => !rng.chance(50),
    };
    let g = rng.below(n_groups);
    let source_repo_hash = match rng.below(6) {
        0 => None,
        1 => Some(String::new()),
        2 => Some("  ".to_string()),
        _ => Some(format!("repo-{:02}", rng.below(n_groups.min(7) + 1))),
    };
    Spec {
        case_id: format!("case-{g:03}"),
        generation: if int_edge && rng.chance(3) {
            u32::MAX
        } else {
            rng.below(30) as u32
        },
        operator: OPS[rng.below(OPS.len() as u64) as usize].to_string(),
        parent_count: if int_edge && rng.chance(3) {
            usize::MAX
        } else {
            rng.below(5) as usize
        },
        seat_diversity: col_f64(rng, prof[0], consts[0]),
        active_defaults: if int_edge && rng.chance(3) {
            usize::MAX
        } else {
            rng.below(25) as usize
        },
        risk_hint: col_f64(rng, prof[1], consts[1]),
        el,
        a: if prof[2] == 1 {
            col_f64(rng, 1, 0.0)
        } else {
            (rng.below(2)) as f64
        },
        w: if prof[3] == 1 {
            col_f64(rng, 1, 0.0)
        } else {
            (rng.below(2)) as f64
        },
        cov: col_f64(rng, prof[4], consts[4]),
        tok: if int_edge && rng.chance(3) {
            [u64::MAX, 0, (1 << 53) + 1, 1 << 63][rng.below(4) as usize]
        } else {
            rng.below(100_000)
        },
        guard_reject_count: u32::from(rng.chance(6)),
        prior_death_rate: col_f64(rng, prof[5], consts[5]),
        source_repo_hash,
    }
}

fn bits(p: &Prediction) -> [u64; 4] {
    [
        p.p_el.to_bits(),
        p.score.to_bits(),
        p.est_tok.to_bits(),
        p.acquisition.to_bits(),
    ]
}

fn obits(p: &oracle::Prediction) -> [u64; 4] {
    [
        p.p_el.to_bits(),
        p.score.to_bits(),
        p.est_tok.to_bits(),
        p.acquisition.to_bits(),
    ]
}

/// Resultado de CV normalizado: métricas por bits o error por código y datos.
fn cv_key(r: Res<CvMetrics>) -> String {
    match r {
        Ok(m) => format!(
            "ok {} {} {:016x} {:016x} {:016x}",
            m.model,
            m.folds,
            m.mse_score.to_bits(),
            m.el_accuracy.to_bits(),
            m.tok_mae.to_bits()
        ),
        Err(e) => format!("err {:?} {}", e.code, e.data),
    }
}

fn ocv_key(r: Res<oracle::CvMetrics>) -> String {
    match r {
        Ok(m) => format!(
            "ok {} {} {:016x} {:016x} {:016x}",
            m.model,
            m.folds,
            m.mse_score.to_bits(),
            m.el_accuracy.to_bits(),
            m.tok_mae.to_bits()
        ),
        Err(e) => format!("err {:?} {}", e.code, e.data),
    }
}

/// Vectores de consulta: los de entrenamiento y otros arbitrarios con bordes.
fn probes(rng: &mut Rng, rows: &[FeatureRow]) -> Vec<[f64; FEATURE_DIM]> {
    let mut out: Vec<[f64; FEATURE_DIM]> = rows.iter().map(FeatureRow::to_vec).collect();
    for _ in 0..4 {
        let mut x = [0.0; FEATURE_DIM];
        for v in &mut x {
            *v = edge_f64(rng);
        }
        out.push(x);
    }
    out
}

fn check_model<S, O>(
    case: u64,
    tag: &str,
    rng: &mut Rng,
    rows: &[FeatureRow],
    orows: &[oracle::FeatureRow],
) where
    S: Surrogate + Default,
    O: oracle::Surrogate + Default,
{
    let qs = probes(rng, rows);
    let mut s = S::default();
    let mut o = O::default();
    s.fit(rows);
    o.fit(orows);
    for x in &qs {
        assert_eq!(
            bits(&s.predict(x)),
            obits(&o.predict(x)),
            "case {case} {tag} fit/predict x={x:?}"
        );
    }

    // `fit_masked` directo: folds aleatorios, incluido el fold de entrenamiento vacío.
    let n = rows.len();
    let mut xs: Vec<[f64; FEATURE_DIM]> = rows.iter().map(FeatureRow::to_vec).collect();
    if rng.chance(3) {
        for x in &mut xs {
            x[7] = edge_f64(rng);
        }
    }
    let ys: Vec<f64> = rows
        .iter()
        .map(|r| {
            if r.el {
                0.6 * r.a + 0.25 * r.cov + 0.15 * r.w
            } else {
                0.0
            }
        })
        .collect();
    let el: Vec<bool> = rows.iter().map(|r| r.el).collect();
    let tok: Vec<u64> = rows.iter().map(|r| r.tok).collect();
    let k = 1 + rng.below(4) as u32;
    let all_skipped = rng.chance(5);
    let fold_of: Vec<u32> = (0..n)
        .map(|_| {
            if all_skipped {
                0
            } else {
                rng.below(u64::from(k)) as u32
            }
        })
        .collect();
    let skip = rng.below(u64::from(k)) as u32;
    let override_prior = rng.chance(2);
    let mut s = S::default();
    let mut o = O::default();
    s.fit_masked(rows, &xs, &ys, &el, &tok, &fold_of, skip, override_prior);
    o.fit_masked(orows, &xs, &ys, &el, &tok, &fold_of, skip, override_prior);
    for x in &qs {
        assert_eq!(
            bits(&s.predict(x)),
            obits(&o.predict(x)),
            "case {case} {tag} fit_masked x={x:?}"
        );
    }

    let k_folds = match rng.below(6) {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => usize::MAX,
        _ => 2 + rng.below(8) as usize,
    };
    assert_eq!(
        cv_key(group_kfold_cv::<S>(rows, k_folds)),
        ocv_key(oracle::group_kfold_cv::<O>(orows, k_folds)),
        "case {case} {tag} group_kfold_cv k={k_folds}"
    );
    for cultural in [false, true] {
        assert_eq!(
            cv_key(group_kfold_cv_cultural::<S>(rows, k_folds, cultural)),
            ocv_key(oracle::group_kfold_cv_cultural::<O>(
                orows, k_folds, cultural
            )),
            "case {case} {tag} group_kfold_cv_cultural k={k_folds} cultural={cultural}"
        );
    }
}

fn run_case(case: u64) {
    let mut rng = Rng(SEED ^ case.wrapping_mul(0xD134_2543_DE82_EF95));
    let specs = gen_rows(&mut rng, case);
    let rows: Vec<FeatureRow> = specs.iter().map(|s| build_row!(FeatureRow, s)).collect();
    let orows: Vec<oracle::FeatureRow> = specs
        .iter()
        .map(|s| build_row!(oracle::FeatureRow, s))
        .collect();
    for (r, o) in rows.iter().zip(&orows) {
        assert_eq!(
            r.to_vec().map(f64::to_bits),
            o.to_vec().map(f64::to_bits),
            "case {case} to_vec"
        );
    }
    check_model::<ContextualBandit, oracle::ContextualBandit>(
        case, "bandit", &mut rng, &rows, &orows,
    );
    check_model::<LinearStumpBaseline, oracle::LinearStumpBaseline>(
        case, "stump", &mut rng, &rows, &orows,
    );
}

#[test]
fn surrogate_v3_matches_v2_oracle_bit_for_bit() {
    let workers: Vec<_> = (0..THREADS)
        .map(|t| {
            std::thread::spawn(move || {
                let mut case = t;
                while case < CASES {
                    run_case(case);
                    case += THREADS;
                }
            })
        })
        .collect();
    for w in workers {
        w.join().expect("oracle worker panicked");
    }
}

#[test]
fn surrogate_v3_edge_shapes_match_v2_oracle() {
    // Bordes fijos además del muestreo: N=0, 1, 2 y N grande con todas las columnas constantes.
    for n in [0usize, 1, 2, 20_000] {
        let spec = Spec {
            case_id: "case-0".to_string(),
            generation: 3,
            operator: "flip".to_string(),
            parent_count: 1,
            seat_diversity: 0.5,
            active_defaults: 6,
            risk_hint: 0.25,
            el: true,
            a: 1.0,
            w: 0.0,
            cov: 0.75,
            tok: 3_668,
            guard_reject_count: 0,
            prior_death_rate: 0.75,
            source_repo_hash: None,
        };
        let mut specs = vec![spec; n];
        if n >= 2 {
            specs[n - 1].case_id = "case-1".to_string();
        }
        let rows: Vec<FeatureRow> = specs.iter().map(|s| build_row!(FeatureRow, s)).collect();
        let orows: Vec<oracle::FeatureRow> = specs
            .iter()
            .map(|s| build_row!(oracle::FeatureRow, s))
            .collect();
        let mut rng = Rng(n as u64);
        check_model::<ContextualBandit, oracle::ContextualBandit>(
            n as u64, "bandit", &mut rng, &rows, &orows,
        );
        check_model::<LinearStumpBaseline, oracle::LinearStumpBaseline>(
            n as u64, "stump", &mut rng, &rows, &orows,
        );
    }
}
