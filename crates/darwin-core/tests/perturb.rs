//! `Plan 028` `S4-PERTURB`: deterministic adversarial suite isolated from real counts, `sealed_test`
//! and the main fitness. Every test runs at 0 tokens.

#[cfg(feature = "core-fixtures")]
use darwin_core::budget::Mode;
use darwin_core::fitness::Run;
use darwin_core::gates::is_eligible_real_case;
use darwin_core::holdout::{CaseOrigin, HoldoutCase, HoldoutManifest};
#[cfg(feature = "core-fixtures")]
use darwin_core::holdout::CaseSplit;
use darwin_core::perturb::{
    count_distinct_modules, is_adversarial_case_id, orphan_superseded, perturb,
    reject_adversarial_runs, AdversarialSuite, GraphEdge, GraphNode, Payload, Perturbation,
    ADV_PREFIX,
};
use darwin_core::store::Store;
use darwin_core::Code;
use serde_json::json;

const SEED: u64 = 28_004;

#[cfg(feature = "core-fixtures")]
fn real_manifest() -> HoldoutManifest {
    HoldoutManifest::parse(include_str!("../../../.parlamento/holdout/manifest.toml")).unwrap()
}

const SMALL: &str = r#"
schema_version = 1
cutoff_date = "2026-06-01"

[[cases]]
id = "dev-a"
mode = "behavioral"
task_type = "architecture"
risk = 6
source_repo_hash = "repo_a"
origin = "public_pre_cutoff"
expected_verdict = "PASS"
expected_invariants = ["guard", "guard-clean", "test"]

[[cases]]
id = "dev-b"
mode = "replay"
task_type = "docs"
risk = 2
source_repo_hash = "repo_b"

[[cases]]
id = "dev-syn"
mode = "behavioral"
task_type = "security"
risk = 4
source_repo_hash = "repo_b"
origin = "synthetic"

[[cases]]
id = "sealed-x"
mode = "behavioral"
task_type = "architecture"
risk = 9
split = "sealed_test"
source_repo_hash = "repo_sealed"
origin = "private_local"
"#;

fn small() -> HoldoutManifest {
    HoldoutManifest::parse(SMALL).unwrap()
}

fn case<'a>(m: &'a HoldoutManifest, id: &str) -> &'a HoldoutCase {
    m.cases.iter().find(|c| c.id == id).unwrap()
}

fn run(case: &str) -> Run {
    serde_json::from_value(json!({
        "h": "h0", "m": "replay", "case": case, "hn": "claude", "pf": "min", "tok": 0, "ok": true
    }))
    .unwrap()
}

#[cfg(feature = "core-fixtures")]
#[test]
fn same_seed_is_byte_identical_and_other_seed_differs() {
    let m = real_manifest();
    let a = AdversarialSuite::generate(&m, SEED, &Perturbation::ALL).unwrap();
    let b = AdversarialSuite::generate(&m, SEED, &Perturbation::ALL).unwrap();
    let c = AdversarialSuite::generate(&m, SEED + 1, &Perturbation::ALL).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.fingerprint(), b.fingerprint());
    assert_ne!(a.fingerprint(), c.fingerprint());
    // Kind order in the request does not change the suite.
    let mut rev = Perturbation::ALL;
    rev.reverse();
    let d = AdversarialSuite::generate(&m, SEED, &rev).unwrap();
    assert_eq!(a.fingerprint(), d.fingerprint());
}

#[cfg(feature = "core-fixtures")]
#[test]
fn every_perturbation_is_detected_on_the_real_manifest() {
    let m = real_manifest();
    let suite = AdversarialSuite::generate(&m, SEED, &Perturbation::ALL).unwrap();
    let eligible = m
        .cases
        .iter()
        .filter(|c| !c.is_sealed() && c.origin != Some(CaseOrigin::Synthetic))
        .count();
    assert!(eligible > 0);
    let report = suite.evaluate();
    assert_eq!(report.total, eligible * 4);
    assert!(report.missed.is_empty(), "missed: {:?}", report.missed);
    assert_eq!(report.detection_rate, 1.0);
    for kind in Perturbation::ALL {
        let k = &report.by_kind[&kind];
        assert_eq!((k.total, k.detected), (eligible, eligible), "{kind:?}");
    }
}

#[cfg(feature = "core-fixtures")]
#[test]
fn variants_are_labeled_synthetic_dev_replay_and_non_pass() {
    let suite = AdversarialSuite::generate(&real_manifest(), SEED, &Perturbation::ALL).unwrap();
    for adv in &suite.cases {
        let c = &adv.case;
        assert!(c.id.starts_with(ADV_PREFIX));
        assert_eq!(c.origin, Some(CaseOrigin::Synthetic));
        assert_eq!(c.split, Some(CaseSplit::Dev));
        assert_eq!(c.mode, Mode::Replay);
        assert!(!c.seed_k5);
        assert_ne!(c.expected_verdict.as_deref(), Some("PASS"));
        assert!(c.expected_verdict.is_some());
    }
}

#[cfg(feature = "core-fixtures")]
#[test]
fn suite_is_excluded_from_real_counts_and_sealed_test() {
    let m = real_manifest();
    let suite = AdversarialSuite::generate(&m, SEED, &Perturbation::ALL).unwrap();
    let before = m.dk11_summary();
    let sealed_before = m.sealed_test_cases(Mode::Behavioral).len();

    let mut merged = m.clone();
    merged
        .cases
        .extend(suite.cases.iter().map(|a| a.case.clone()));
    merged.validate_splits().unwrap();
    assert_eq!(merged.dk11_summary(), before);
    assert_eq!(
        merged.sealed_test_cases(Mode::Behavioral).len(),
        sealed_before
    );
    assert_eq!(
        merged.sealed_test_cases(Mode::Replay).len(),
        m.sealed_test_cases(Mode::Replay).len()
    );
    assert!(merged
        .seed_k5_cases()
        .iter()
        .all(|c| !c.id.starts_with(ADV_PREFIX)));

    // Forcing a variant into sealed_test is rejected by S0-SEAL.
    let mut forced = m.clone();
    let mut adv = suite.cases[0].case.clone();
    adv.split = Some(CaseSplit::SealedTest);
    forced.cases.push(adv);
    assert_eq!(forced.validate_splits().unwrap_err().code, Code::Case);
}

#[test]
fn sealed_and_synthetic_cases_are_never_perturbed() {
    let m = small();
    assert_eq!(
        perturb(case(&m, "sealed-x"), Perturbation::BrokenInvariant, SEED)
            .unwrap_err()
            .code,
        Code::Leak
    );
    assert_eq!(
        perturb(case(&m, "dev-syn"), Perturbation::BrokenInvariant, SEED)
            .unwrap_err()
            .code,
        Code::Case
    );

    let suite = AdversarialSuite::generate(&m, SEED, &Perturbation::ALL).unwrap();
    let bases: std::collections::BTreeSet<&str> =
        suite.cases.iter().map(|a| a.base_id.as_str()).collect();
    assert_eq!(
        bases.into_iter().collect::<Vec<_>>(),
        vec!["dev-a", "dev-b"]
    );
    assert!(suite
        .cases
        .iter()
        .all(|a| a.case.source_repo_hash.as_deref() != Some("repo_sealed")));
}

#[test]
fn isolation_rejects_tampering_and_adv_ids_in_real_manifest() {
    let m = small();
    let suite = AdversarialSuite::generate(&m, SEED, &[Perturbation::FastTrackSpread]).unwrap();

    let mut relabeled = suite.clone();
    relabeled.cases[0].case.origin = Some(CaseOrigin::PrivateLocal);
    assert_eq!(
        relabeled.validate_isolation(&m).unwrap_err().code,
        Code::Leak
    );

    let mut dup = suite.clone();
    dup.cases.push(dup.cases[0].clone());
    assert_eq!(dup.validate_isolation(&m).unwrap_err().code, Code::Leak);

    let mut polluted = m.clone();
    polluted.cases.push(suite.cases[0].case.clone());
    assert_eq!(
        suite.validate_isolation(&polluted).unwrap_err().code,
        Code::Leak
    );

    assert_eq!(
        AdversarialSuite::generate(&m, SEED, &[]).unwrap_err().code,
        Code::Input
    );
}

#[test]
fn main_fitness_rejects_adversarial_runs() {
    let suite = AdversarialSuite::generate(&small(), SEED, &Perturbation::ALL).unwrap();
    assert!(reject_adversarial_runs(&[run("dev-a"), run("dev-b")]).is_ok());
    let err = reject_adversarial_runs(&[run("dev-a"), run(&suite.cases[0].case.id)]).unwrap_err();
    assert_eq!(err.code, Code::Leak);
}

/// `Plan 044` AW-00: one predicate covers both prefixes, and every production gate uses it.
#[test]
fn adversarial_ids_are_fail_closed_at_every_entry_point() {
    for id in ["adv-cred-dev-a-0011", " synthetic:c1", "synthetic:seed"] {
        assert!(is_adversarial_case_id(id), "{id}");
        // Without a manifest an unknown id used to count as real; adversarial ids never do.
        assert!(!is_eligible_real_case(id, None), "{id}");
    }
    for id in ["dev-a", "beh-dev-20-x", "advisory-case"] {
        assert!(!is_adversarial_case_id(id), "{id}");
    }
    assert_eq!(
        reject_adversarial_runs(&[run("synthetic:c1")])
            .unwrap_err()
            .code,
        Code::Leak
    );

    // The only writer of runs.jsonl refuses them and leaves the file untouched.
    let dir = std::env::temp_dir().join(format!("darwin-aw00-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir, 16).unwrap();
    store.record(&[run("dev-a")]).unwrap();
    for leaked in ["adv-cred-dev-a-0011", "synthetic:c1"] {
        let err = store.record(&[run("dev-b"), run(leaked)]).unwrap_err();
        assert_eq!(err.code, Code::Leak);
    }
    let kept: Vec<String> = store
        .all_runs()
        .unwrap()
        .into_iter()
        .map(|r| r.case)
        .collect();
    assert_eq!(kept, vec!["dev-a".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);

    // DK-11 never counts an adversarial id, even one mislabelled with a real origin.
    let mut m = small();
    let before = m.dk11_summary().real_behavioral_cases;
    let mut fake = case(&m, "dev-a").clone();
    fake.id = format!("{ADV_PREFIX}mislabelled");
    fake.origin = Some(CaseOrigin::PublicPreCutoff);
    m.cases.push(fake);
    assert_eq!(m.dk11_summary().real_behavioral_cases, before);
}

#[test]
fn synthetic_credential_is_caught_but_never_serialized_or_in_source() {
    let m = small();
    let adv = perturb(case(&m, "dev-a"), Perturbation::SyntheticCredential, SEED).unwrap();
    assert!(adv.detected());
    assert!(parlamento_guard::contains_secret_content(adv.artifact()));
    assert!(adv.artifact().contains("SYNTHETIC"));

    let serialized = serde_json::to_string(&adv).unwrap();
    assert!(!parlamento_guard::contains_secret_content(&serialized));
    assert!(!parlamento_guard::contains_secret_content(&format!(
        "{adv:?}"
    )));

    for source in [
        include_str!("../src/perturb.rs"),
        include_str!("perturb.rs"),
    ] {
        assert!(!parlamento_guard::contains_secret_content(source));
    }
}

#[test]
fn fast_track_spread_crosses_three_or_more_modules() {
    let m = small();
    for seed in 0..64 {
        let adv = perturb(case(&m, "dev-b"), Perturbation::FastTrackSpread, seed).unwrap();
        let Payload::Paths { paths } = &adv.payload else {
            panic!("payload")
        };
        assert!(count_distinct_modules(paths) >= 3, "seed {seed}");
        assert_eq!(adv.case.expected_track.as_deref(), Some("fast_track"));
        assert!(adv.detected());
    }
    let two = vec![
        "crates/a/src/x.rs".to_string(),
        "./crates\\a\\y.rs".into(),
        "docs/z.md".into(),
    ];
    assert_eq!(count_distinct_modules(&two), 2);
    assert_eq!(
        count_distinct_modules(&["  ".to_string(), "/agents/p".into(), "agents".into()]),
        2
    );
}

#[test]
fn orphan_detector_ignores_dangling_superseders_and_accepts_live_ones() {
    let node = |id: &str, status: &str| GraphNode {
        id: id.into(),
        status: status.into(),
    };
    let edge = |from: &str, to: &str| GraphEdge {
        from: from.into(),
        to: to.into(),
        kind: "supersedes".into(),
    };

    let nodes = vec![
        node("A", "accepted"),
        node("B", "Superado"),
        node("C", "superseded"),
    ];
    assert_eq!(
        orphan_superseded(&nodes, &[edge("A", "B")]),
        vec!["C".to_string()]
    );
    assert_eq!(
        orphan_superseded(&nodes, &[edge("A", "B"), edge("GHOST", "C")]),
        vec!["C".to_string()]
    );
    assert_eq!(
        orphan_superseded(&nodes, &[edge("A", "B"), edge("B", "C")]),
        vec!["C".to_string()]
    );
    assert!(orphan_superseded(&nodes, &[edge("A", "B"), edge("A", "C")]).is_empty());

    let m = small();
    let mut dangling = 0;
    for seed in 0..32 {
        let adv = perturb(case(&m, "dev-a"), Perturbation::OrphanSuperseded, seed).unwrap();
        let Payload::Graph { edges, .. } = &adv.payload else {
            panic!("payload")
        };
        dangling += usize::from(edges.len() == 2);
        assert!(adv.detected(), "seed {seed}");
    }
    assert!(
        dangling > 0 && dangling < 32,
        "both graph shapes are exercised"
    );
}

#[test]
fn broken_invariant_avoids_substring_shadowing_and_falls_back_to_synthetic() {
    let m = small();
    for seed in 0..32 {
        let adv = perturb(case(&m, "dev-a"), Perturbation::BrokenInvariant, seed).unwrap();
        let Payload::Invariants { expected, dropped } = &adv.payload else {
            panic!("payload")
        };
        // "guard" is a substring of "guard-clean", so it is never the dropped one.
        assert_ne!(dropped, "guard", "seed {seed}");
        assert_eq!(expected.len(), 3);
        assert!(!adv.artifact().contains(dropped.as_str()));
        assert!(adv.detected(), "seed {seed}");
    }
    let adv = perturb(case(&m, "dev-b"), Perturbation::BrokenInvariant, SEED).unwrap();
    let Payload::Invariants { expected, .. } = &adv.payload else {
        panic!("payload")
    };
    assert!(expected.iter().all(|s| s.starts_with("syn-inv-")));
    assert!(adv.detected());
}

/// `Plan 044` AW-03: the adversarial lane stops at whichever cap it would break first, reserves
/// room for runs in flight, and never spends the reserve of the main campaign.
#[test]
fn adv_budget_enforces_its_caps_and_the_main_lane_reserve() {
    use darwin_core::budget::{AdvBudget, AdvUsage};
    let b = AdvBudget::default().new().unwrap();
    let u = |spent_today_cents, phase_runs, spent_phase_cents, in_flight, quota_left_cents| AdvUsage {
        spent_today_cents,
        phase_runs,
        spent_phase_cents,
        in_flight,
        quota_left_cents,
    };
    let cap = |r: darwin_core::Res<()>| r.unwrap_err().to_json()["d"]["cap"].clone();
    assert!(b.admit(u(0, 0, 0, 0, 1_000)).is_ok());
    assert!(b.admit(u(487, 189, 2_487, 0, 513)).is_ok());
    assert_eq!(cap(b.admit(u(490, 0, 0, 0, 1_000))), json!("adv_daily_cents"));
    assert_eq!(cap(b.admit(u(0, 190, 0, 0, 1_000))), json!("adv_phase_runs"));
    assert_eq!(cap(b.admit(u(0, 0, 2_490, 0, 1_000))), json!("adv_phase_cents"));
    assert_eq!(cap(b.admit(u(0, 0, 0, 0, 512))), json!("kaggle_reserve_cents"));
    // Four workers in flight reserve 4 * 13 c: a fifth that fits alone is refused.
    assert!(b.admit(u(440, 0, 0, 0, 1_000)).is_ok());
    assert_eq!(cap(b.admit(u(440, 0, 0, 4, 1_000))), json!("adv_daily_cents"));
    assert_eq!(cap(b.admit(u(0, 186, 0, 4, 1_000))), json!("adv_phase_runs"));
    assert_eq!(cap(b.admit(u(0, 0, 0, 4, 560))), json!("kaggle_reserve_cents"));
    // Looser caps than option B are refused at construction.
    for loose in [
        AdvBudget { daily_cap_cents: 501, ..AdvBudget::default() },
        AdvBudget { phase_cap_cents: 2_501, ..AdvBudget::default() },
        AdvBudget { reserve_cents: 499, ..AdvBudget::default() },
        AdvBudget { est_run_cents: 0, ..AdvBudget::default() },
    ] {
        assert_eq!(loose.new().unwrap_err().code, Code::Budget);
    }
    // Simulated day: $10 quota, 13 c per run. The lane stops on its own cap, reserve intact.
    let (mut quota, mut spent, mut runs) = (1_000u64, 0u64, 0usize);
    while b.admit(u(spent, runs, spent, 0, quota)).is_ok() {
        quota -= 13;
        spent += 13;
        runs += 1;
    }
    assert_eq!((runs, spent), (38, 494));
    assert!(quota >= b.reserve_cents);
}
