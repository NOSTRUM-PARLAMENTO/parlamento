use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use darwin_core::budget::Mode;
use darwin_core::fitness::{score, score_dev_only, Run};
use darwin_core::genome::Genome;
use darwin_core::genome_v2::AgentGenome;
use darwin_core::holdout::HoldoutManifest;
use darwin_core::mutate::{brood, Variant};
use darwin_core::store::{GuardReject, RejectReason, Store, DEFAULT_FOSSIL_CAP};
use darwin_core::surrogate::export_features_with_rejects;
use darwin_core::trajectory::{
    curate_trajectories, curate_trajectories_with_repos, fallback_source_repo_hash,
    partition_trajectories, validate_disjoint_partitions, TrajectoryOutcome, TrajectoryPair,
    TrajectoryPartitions, SEALED_TEST_MIN_REPOS,
};
use darwin_core::Code;
use serde_json::json;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("darwin_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn sample_catalog() -> serde_json::Value {
    json!({
        "chambers": {
            "lower_house": { "harness": "claude", "model": "Opus 5.5", "family": "Anthropic" },
            "senate": { "harness": "antigravity", "model": "Gemini 4 Neon", "family": "Google" },
            "budget": { "harness": "antigravity", "model": "Gemini 4 Neon", "family": "Google" },
            "president": { "harness": "antigravity", "model": "Gemini 4 Carbon", "family": "Google" }
        },
        "skills": [
            {
                "name": "s1",
                "origin": "plugin",
                "roles": ["lower_house", "senate"],
                "defaults": ["lower_house"]
            },
            {
                "name": "s2",
                "origin": "plugin",
                "roles": ["senate", "budget"],
                "defaults": ["senate"]
            }
        ]
    })
}

fn sample_run(h: &str, case: &str, mode: Mode, ok: bool) -> Run {
    Run {
        h: h.to_string(),
        m: mode,
        case: case.to_string(),
        hn: "claude".to_string(),
        pf: "min".to_string(),
        tok: 3668,
        ok,
        win: ok,
        gf: 0,
        rr: 0,
        ip: 0,
        cf: 0,
        cov: if ok { 1.0 } else { 0.0 },
        amp: 1,
        graph_hash: None,
        rules_source_hash: None,
        wasm_hash: None,
        model: Some("Opus 5.5".to_string()),
        family: Some("Anthropic".to_string()),
        seat: Some("lower_house".to_string()),
        judge_model: None,
        judge_family: None,
        rep: 0,
        seed: None,
        runtime_hash: None,
        run_id: None,
        confidence: None,
        repo: None,
    }
}

#[test]
fn s0_seal_rejects_repo_overlap_between_dev_and_sealed_test() {
    let toml_text = r#"
schema_version = 1
cutoff_date = "2026-06-01"

[[cases]]
id = "dev-01"
mode = "behavioral"
task_type = "architecture"
risk = 8
split = "dev"
source_repo_hash = "repo_shared_01"
origin = "public_pre_cutoff"

[[cases]]
id = "sealed-01"
mode = "behavioral"
task_type = "architecture"
risk = 10
split = "sealed_test"
source_repo_hash = "repo_shared_01"
origin = "public_post_cutoff"
event_date = "2026-09-15"
"#;
    let err = HoldoutManifest::parse(toml_text).unwrap_err();
    assert_eq!(err.code, Code::Leak);
}

#[test]
fn s0_seal_enforces_post_cutoff_or_private_local_and_blocks_synthetic_in_sealed_test() {
    let pre_cutoff = r#"
schema_version = 1
cutoff_date = "2026-06-01"

[[cases]]
id = "sealed-pre"
mode = "behavioral"
task_type = "security"
risk = 12
split = "sealed_test"
source_repo_hash = "repo_a"
origin = "public_post_cutoff"
event_date = "2026-05-01"
"#;
    assert_eq!(HoldoutManifest::parse(pre_cutoff).unwrap_err().code, Code::Case);

    let synthetic = r#"
schema_version = 1
cutoff_date = "2026-06-01"

[[cases]]
id = "sealed-syn"
mode = "behavioral"
task_type = "security"
risk = 12
split = "sealed_test"
source_repo_hash = "repo_b"
origin = "synthetic"
"#;
    assert_eq!(HoldoutManifest::parse(synthetic).unwrap_err().code, Code::Case);

    let valid = r#"
schema_version = 1
cutoff_date = "2026-06-01"

[[cases]]
id = "dev-01"
mode = "behavioral"
task_type = "docs"
risk = 4
split = "dev"
source_repo_hash = "repo_dev_1"
origin = "public_pre_cutoff"

[[cases]]
id = "sealed-post"
mode = "behavioral"
task_type = "security"
risk = 12
split = "sealed_test"
source_repo_hash = "repo_sealed_1"
origin = "public_post_cutoff"
event_date = "2026-08-10"

[[cases]]
id = "sealed-local"
mode = "behavioral"
task_type = "architecture"
risk = 9
split = "sealed_test"
source_repo_hash = "repo_sealed_2"
origin = "private_local"
"#;
    let manifest = HoldoutManifest::parse(valid).unwrap();
    assert_eq!(manifest.dev_cases(Mode::Behavioral).len(), 1);
    assert_eq!(manifest.sealed_test_cases(Mode::Behavioral).len(), 2);
}

#[test]
fn s0_seal_rotating_dev_folds_preserve_repo_grouping_and_fitness_blocks_sealed_test() {
    let toml_text = r#"
schema_version = 1
cutoff_date = "2026-06-01"

[[cases]]
id = "dev-r1-a"
mode = "behavioral"
task_type = "bugfix"
risk = 6
split = "dev"
source_repo_hash = "repo_1"

[[cases]]
id = "dev-r1-b"
mode = "behavioral"
task_type = "bugfix"
risk = 7
split = "dev"
source_repo_hash = "repo_1"

[[cases]]
id = "dev-r2-a"
mode = "behavioral"
task_type = "security"
risk = 9
split = "dev"
source_repo_hash = "repo_2"

[[cases]]
id = "dev-r3-a"
mode = "behavioral"
task_type = "architecture"
risk = 10
split = "dev"
source_repo_hash = "repo_3"

[[cases]]
id = "sealed-r4-a"
mode = "behavioral"
task_type = "architecture"
risk = 12
split = "sealed_test"
source_repo_hash = "repo_4"
origin = "private_local"
"#;
    let manifest = HoldoutManifest::parse(toml_text).unwrap();

    for fold in 0..3 {
        let (train, val) = manifest
            .rotating_dev_fold(Mode::Behavioral, 3, fold)
            .unwrap();
        assert!(!train.is_empty());
        assert!(!val.is_empty());
        let train_repos: BTreeSet<&str> = train.iter().map(|c| c.effective_repo_hash()).collect();
        let val_repos: BTreeSet<&str> = val.iter().map(|c| c.effective_repo_hash()).collect();
        assert!(train_repos.is_disjoint(&val_repos));
        assert!(!train_repos.contains("repo_4"));
        assert!(!val_repos.contains("repo_4"));
    }

    let dev_runs = vec![sample_run("h1", "dev-r1-a", Mode::Behavioral, true)];
    assert!(score_dev_only(&dev_runs, &manifest).is_ok());

    let leaked_runs = vec![
        sample_run("h1", "dev-r1-a", Mode::Behavioral, true),
        sample_run("h1", "sealed-r4-a", Mode::Behavioral, true),
    ];
    let err = score_dev_only(&leaked_runs, &manifest).unwrap_err();
    assert_eq!(err.code, Code::Leak);
}

#[test]
fn mc_s0_trajectory_pair_requires_repo_hash_and_enforces_disjoint_4way_partitions() {
    let base = sample_catalog();
    let (g, niche) = Genome::read(&base).unwrap();
    let adam = Variant::genesis(g);
    let kids = brood(&adam, None, &niche, 7, 1, &|_| true).unwrap();
    let runs = vec![sample_run(&kids[0].h, "case-legacy-01", Mode::Replay, true)];

    // Transitional fallback by case_id when explicit repo map is absent.
    let pairs_fb = curate_trajectories("parlamento-v2", &[adam.clone(), kids[0].clone()], &[], &runs).unwrap();
    assert_eq!(pairs_fb.len(), 1);
    assert_eq!(
        pairs_fb[0].source_repo_hash,
        fallback_source_repo_hash("case-legacy-01")
    );
    assert_eq!(pairs_fb[0].case_id.as_deref(), Some("case-legacy-01"));

    // Explicit source_repo_hash mapping overrides fallback.
    let mut repo_map = BTreeMap::new();
    repo_map.insert("case-legacy-01".to_string(), "repo_hash_explicit_01".to_string());
    let pairs_ex = curate_trajectories_with_repos(
        "parlamento-v2",
        &[adam, kids[0].clone()],
        &[],
        &runs,
        &repo_map,
    )
    .unwrap();
    assert_eq!(pairs_ex[0].source_repo_hash, "repo_hash_explicit_01");

    // Deterministic 4-way partition across 18 distinct repositories (2 pairs per repo).
    let mut synthetic_pairs = Vec::new();
    for repo_idx in 0..18 {
        for sub in 0..2 {
            synthetic_pairs.push(TrajectoryPair {
                agent_schema: "parlamento-v2".to_string(),
                case_id: Some(format!("case_{repo_idx}_{sub}")),
                source_repo_hash: format!("repo_hash_{repo_idx:02}"),
                genome_before: format!("parent_{repo_idx}"),
                diff_op: "flip".to_string(),
                genome_after: format!("child_{repo_idx}_{sub}"),
                fitness_delta: 0.1,
                outcome: TrajectoryOutcome::Winner,
            });
        }
    }
    let p1 = partition_trajectories(&synthetic_pairs, 42).unwrap();
    let p2 = partition_trajectories(&synthetic_pairs, 42).unwrap();
    assert_eq!(p1, p2);
    let sealed_repos: BTreeSet<&str> = p1
        .sealed_test
        .iter()
        .map(|p| p.source_repo_hash.as_str())
        .collect();
    assert!(sealed_repos.len() >= SEALED_TEST_MIN_REPOS);
    assert!(validate_disjoint_partitions(&p1, true).is_ok());

    // Tamper: copy one pair's source_repo_hash from sealed_test into dev_train -> must fail with Code::Leak.
    let mut leaked_repo = p1.clone();
    let mut bad = leaked_repo.sealed_test[0].clone();
    bad.case_id = Some("brand_new_case".to_string());
    leaked_repo.dev_train.push(bad);
    assert_eq!(
        validate_disjoint_partitions(&leaked_repo, true)
            .unwrap_err()
            .code,
        Code::Leak
    );

    // Tamper: copy one case_id into dev_cal with a different repo hash -> must fail with Code::Leak.
    let mut leaked_case = p1.clone();
    let mut bad_case = leaked_case.sealed_test[0].clone();
    bad_case.source_repo_hash = "repo_hash_99".to_string();
    leaked_case.dev_cal.push(bad_case);
    assert_eq!(
        validate_disjoint_partitions(&leaked_case, true)
            .unwrap_err()
            .code,
        Code::Leak
    );

    // Fewer than 10 distinct repos in sealed_test -> must fail with Code::Case.
    let too_small = TrajectoryPartitions {
        dev_train: synthetic_pairs[0..2].to_vec(),
        dev_cal: synthetic_pairs[2..4].to_vec(),
        dev_select: synthetic_pairs[4..6].to_vec(),
        sealed_test: synthetic_pairs[6..8].to_vec(),
    };
    assert_eq!(
        validate_disjoint_partitions(&too_small, true)
            .unwrap_err()
            .code,
        Code::Case
    );
}

#[test]
fn mc_b2_guard_rejects_and_lineage_integrity_verify_parent_id_and_export_features() {
    let dir = temp_dir("mc_b2");
    let store = Store::open(&dir, DEFAULT_FOSSIL_CAP).unwrap();
    let base = sample_catalog();
    let (g, niche) = Genome::read(&base).unwrap();
    let adam = Variant::genesis(g);
    let kids = brood(&adam, None, &niche, 13, 2, &|_| true).unwrap();
    store.born(&[adam.clone(), kids[0].clone(), kids[1].clone()]).unwrap();

    // Illuminate archive with verifiable parent_id for kids[0].
    let runs = vec![
        sample_run(&adam.h, "rep-01", Mode::Replay, true),
        sample_run(&kids[0].h, "rep-01", Mode::Replay, true),
    ];
    store.record(&runs).unwrap();
    let ranked = score(&runs);
    let kid_fit = ranked.into_iter().find(|f| f.h == kids[0].h).unwrap();
    let mut archive = store.load_archive().unwrap();
    assert!(archive.insert_replay_with_parent(
        AgentGenome::from_v1(kids[0].z.clone()),
        kid_fit,
        Some(adam.h.clone()),
    ));
    store.save_archive(&archive).unwrap();

    // Lineage integrity passes when all parent_ids resolve cleanly.
    let integrity = store.verify_lineage_integrity().unwrap();
    assert_eq!(integrity.living, 3);
    assert_eq!(integrity.archive_elites, 1);
    assert!(integrity.verified_links >= 3);

    // Record deterministic guard rejects and verify export-features surfaces counts.
    store
        .record_guard_rejects(&[
            GuardReject {
                h: kids[0].h.clone(),
                parent_id: Some(adam.h.clone()),
                reason: RejectReason::MissingSlot,
                at: Some("chambers.senate.model".to_string()),
                rejected_diff: "slot:chambers.senate.model".to_string(),
            },
            GuardReject {
                h: kids[0].h.clone(),
                parent_id: Some(adam.h.clone()),
                reason: RejectReason::RegressionEl,
                at: Some("select".to_string()),
                rejected_diff: "op:flip".to_string(),
            },
        ])
        .unwrap();

    let rejects = store.guard_rejects().unwrap();
    assert_eq!(rejects.len(), 2);

    let rows = export_features_with_rejects(
        "parlamento",
        &store.living().unwrap(),
        &store.fossils().unwrap(),
        &store.all_runs().unwrap(),
        &rejects,
    )
    .unwrap();
    let kid_row = rows.iter().find(|r| r.h == kids[0].h).unwrap();
    assert_eq!(kid_row.guard_reject_count, 2);
    assert_eq!(kid_row.reject_by_reason.get("missing_slot"), Some(&1));
    assert_eq!(kid_row.reject_by_reason.get("regression_el"), Some(&1));

    // Guard blocks personal/secret leaks in rejected_diff before touching disk.
    let leak_err = store
        .record_guard_reject(GuardReject {
            h: kids[1].h.clone(),
            parent_id: Some(adam.h.clone()),
            reason: RejectReason::Leak,
            at: Some("diff".to_string()),
            rejected_diff: concat!("sk-ant-api03-", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").to_string(),
        })
        .unwrap_err();
    assert_eq!(leak_err.code, Code::Leak);

    // Corrupt archive parent_id -> verify_lineage_integrity must fail with Code::Hash.
    let mut bad_archive = store.load_archive().unwrap();
    for elite in bad_archive.replay.values_mut() {
        elite.parent_id = Some("nonexistent_parent_hash".to_string());
    }
    store.save_archive(&bad_archive).unwrap();
    assert_eq!(store.verify_lineage_integrity().unwrap_err().code, Code::Hash);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w1_04_05_06_s3_local_dict_s1_revert_filter_s2_macro_f1_and_real_dk11_manifest() {
    use darwin_core::fitness::evaluate_macro_f1;
    use darwin_core::holdout::is_operational_revert;
    use parlamento_guard::PrivateDictionary;

    // S3-LOCAL: private dictionary refuses paths inside a Git worktree and leaves 0 leaks.
    let inside_repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("private.json");
    assert!(PrivateDictionary::load_outside_git(&inside_repo).is_err());

    let dict = PrivateDictionary::from_pairs(vec![
        ("SecretProjectAlpha".to_string(), "PROJ_A".to_string()),
        ("InternalMod".to_string(), "MOD_B".to_string()),
    ]);
    let anon = dict.anonymize("Refactor secretprojectalpha/InternalMod auth layer");
    assert_eq!(anon, "Refactor PROJ_A/MOD_B auth layer");
    assert!(dict.scan_leaks(&anon).is_empty());

    // S1-ORACLE: operational reverts excluded, architectural reverts preserved.
    assert!(is_operational_revert("Revert \"chore(deps): bump serde from 1.0 to 1.1\""));
    assert!(is_operational_revert("Revert \"ci(actions): fix rustfmt workflow\""));
    assert!(!is_operational_revert("Revert \"feat(core): split consensus engine into 3 crates\""));

    // S2-ADR: macro-F1 + explicit false-PASS penalty.
    let perfect = evaluate_macro_f1(&[(true, true), (true, true), (false, false), (false, false)], 0.5);
    assert!((perfect.macro_f1 - 1.0).abs() < 1e-9);
    assert_eq!(perfect.false_pass_penalty, 0.0);

    let false_pass = evaluate_macro_f1(&[(true, true), (true, true), (false, true), (false, false)], 0.5);
    assert!(false_pass.false_pass_penalty > 0.0);
    assert!(false_pass.penalized_score < perfect.penalized_score);

    // P1-DK11: real repo manifest satisfies >= 30 real behavioral cases, >= 30% non-PASS, >= 10 sealed repos.
    let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.parlamento/holdout/manifest.toml");
    if manifest_path.is_file() {
        let manifest = HoldoutManifest::load(&manifest_path).unwrap();
        let summary = manifest.dk11_summary();
        assert!(summary.real_behavioral_cases >= 30, "{summary:?}");
        assert!(summary.non_pass_ratio >= 0.30, "{summary:?}");
        assert!(summary.sealed_test_repos >= 10, "{summary:?}");
        assert!(summary.meets_dk11_static, "{summary:?}");
    }
}

#[test]
fn dn00_dev_behavioral_runs_filters_sealed_and_rejects_adversarial() {
    use darwin_core::store::{dev_behavioral_runs, dev_behavioral_runs_strict};

    let sealed: BTreeSet<String> = ["beh-dev-sealed".to_string()].into_iter().collect();
    let runs = vec![
        sample_run("g1", "beh-dev-01", Mode::Behavioral, true),
        sample_run("g1", "beh-dev-sealed", Mode::Behavioral, true),
        sample_run("g1", "beh-dev-02", Mode::Replay, true),
        sample_run("g1", "rep-dev-03", Mode::Behavioral, false),
    ];

    // Standard boundary silently drops sealed, replay, and non-beh-dev runs.
    let kept = dev_behavioral_runs(&runs, &sealed).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].case, "beh-dev-01");

    // Strict boundary fails closed with Code::Leak when a sealed case is present.
    let err = dev_behavioral_runs_strict(&runs, &sealed).unwrap_err();
    assert_eq!(err.code, Code::Leak);

    // Without sealed cases, strict boundary succeeds.
    let no_sealed = vec![sample_run("g1", "beh-dev-01", Mode::Behavioral, true)];
    let strict_kept = dev_behavioral_runs_strict(&no_sealed, &sealed).unwrap();
    assert_eq!(strict_kept.len(), 1);

    // Both boundaries fail closed with Code::Leak on adversarial case IDs.
    let adv_runs = vec![
        sample_run("g1", "beh-dev-01", Mode::Behavioral, true),
        sample_run("g1", "adv-inj-17", Mode::Behavioral, false),
    ];
    assert_eq!(
        dev_behavioral_runs(&adv_runs, &sealed).unwrap_err().code,
        Code::Leak
    );
    assert_eq!(
        dev_behavioral_runs_strict(&adv_runs, &sealed).unwrap_err().code,
        Code::Leak
    );
}
