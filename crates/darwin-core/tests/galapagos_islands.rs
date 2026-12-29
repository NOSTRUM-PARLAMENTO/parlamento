use std::time::{SystemTime, UNIX_EPOCH};

use darwin_core::islands::{
    frontier_jaccard, migrate_between_islands, Island, IslandFixture, IslandProfile,
};
use darwin_core::Code;
use serde_json::json;

fn temp_root(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("darwin_islands_{tag}_{}_{nanos}", std::process::id()));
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
            { "name": "s1", "origin": "plugin", "roles": ["lower_house", "senate"], "defaults": ["lower_house"] },
            { "name": "s2", "origin": "plugin", "roles": ["senate", "budget"], "defaults": ["senate"] },
            { "name": "s3", "origin": "plugin", "roles": ["lower_house", "president"], "defaults": [] }
        ]
    })
}

fn fixtures_for(rigor: u8, posture: u8, diversity: u8, prefix: &str) -> Vec<IslandFixture> {
    (0..6)
        .map(|i| IslandFixture {
            id: format!("{prefix}-fix-{i}"),
            target_rigor: rigor,
            target_posture: posture,
            target_diversity: diversity,
        })
        .collect()
}

#[test]
fn g1_g2_g3_e1_galapagos_islands_illuminate_speciate_and_migrate_without_leaks() {
    let root = temp_root("e1");
    let base = sample_catalog();

    // G1-ISLAND: lazy materialization rejects < 5 fixtures with Code::Case.
    let too_few = IslandProfile {
        project_hash: "proj_tiny".into(),
        archetype_bin: 0,
        max_workers: 4,
        fixtures: fixtures_for(0, 0, 0, "tiny").into_iter().take(3).collect(),
    };
    assert_eq!(Island::materialize(&root, too_few).err().unwrap().code, Code::Case);

    // Two opposing real-profile islands (strict-rigor vs lean-speed).
    let mut island_a = Island::materialize(
        &root,
        IslandProfile {
            project_hash: "proj_alpha_strict".into(),
            archetype_bin: 2,
            max_workers: 8,
            fixtures: fixtures_for(2, 2, 2, "a"),
        },
    )
    .unwrap();
    let mut island_b = Island::materialize(
        &root,
        IslandProfile {
            project_hash: "proj_beta_lean".into(),
            archetype_bin: 0,
            max_workers: 8,
            fixtures: fixtures_for(0, 0, 0, "b"),
        },
    )
    .unwrap();

    // G3-AUTONOMY: bounded Mode::Replay autonomous evolution at 0 tokens, promote_allowed == false.
    let rep_a = island_a.run_autonomous_replay_tick(&base, 101, 8).unwrap();
    let rep_b = island_b.run_autonomous_replay_tick(&base, 202, 8).unwrap();
    assert!(!rep_a.promote_allowed);
    assert!(!rep_b.promote_allowed);
    assert!(rep_a.filled_cells >= 9, "island A filled {}", rep_a.filled_cells);
    assert!(rep_b.filled_cells >= 9, "island B filled {}", rep_b.filled_cells);

    // E1-DARWIN-EVAL: cross-domain advantage (delta_cov > 0) for each island's champion on its own domain.
    let best_a = island_a
        .archive
        .replay
        .values()
        .max_by(|x, y| x.f.cov.total_cmp(&y.f.cov))
        .unwrap();
    let best_b = island_b
        .archive
        .replay
        .values()
        .max_by(|x, y| x.f.cov.total_cmp(&y.f.cov))
        .unwrap();
    let a_on_a = island_a.evaluate_replay_fitness(&best_a.z, &base).cov;
    let b_on_a = island_a.evaluate_replay_fitness(&best_b.z, &base).cov;
    let b_on_b = island_b.evaluate_replay_fitness(&best_b.z, &base).cov;
    let a_on_b = island_b.evaluate_replay_fitness(&best_a.z, &base).cov;
    assert!(a_on_a > b_on_a, "expected delta_cov > 0 on A: {a_on_a} vs {b_on_a}");
    assert!(b_on_b > a_on_b, "expected delta_cov > 0 on B: {b_on_b} vs {a_on_b}");

    // Jaccard overlap on top-5 frontier cells < 0.5.
    let fa: Vec<usize> = island_a.archive.pareto_frontier(5).iter().map(|e| e.cell).collect();
    let fb: Vec<usize> = island_b.archive.pareto_frontier(5).iter().map(|e| e.cell).collect();
    let jac = frontier_jaccard(&fa, &fb);
    assert!(jac < 0.5, "expected Jaccard < 0.5, got {jac} (fa={fa:?}, fb={fb:?})");

    // G2-MIGRATE: HMAC-SHA256 migration leaks 0 bytes of origin project_hash.
    let (mig, payloads) =
        migrate_between_islands(&root, &island_a, &mut island_b, 2, b"test-hmac-key", &base)
            .unwrap();
    assert!(mig.attempted >= 1);
    assert_eq!(mig.origin_commitment.len(), 64);
    for p in &payloads {
        let raw = serde_json::to_string(p).unwrap();
        assert!(!raw.contains("proj_alpha_strict"));
    }

    let _ = std::fs::remove_dir_all(&root);
}
