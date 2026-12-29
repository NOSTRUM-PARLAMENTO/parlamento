//! Plans 048–050 through `dispatch`: cave genesis and report, the `challenge` op and the
//! `ratchet` ranker and op. Every test runs at 0 tokens.

use std::path::{Path, PathBuf};

#[cfg(feature = "core-fixtures")]
use darwin_core::advworld::AdvSuite;
use darwin_core::genome::Genome;
use parlamento::interfaces::darwin::dispatch;
use serde_json::{json, Value};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("darwin-p48-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Fixture(dir)
}

fn call(op: &str, mut args: Value) -> Result<Value, Value> {
    args["op"] = json!(op);
    args["repo"] = json!(repo().to_string_lossy());
    dispatch(&args).map_err(|fault| fault.to_json())
}

/// The Kaggle campaign base, as `campaign::auto` builds it.
fn kaggle_base() -> Value {
    let mut base: Value =
        serde_json::from_str(include_str!("../baml_src/catalog.json")).unwrap();
    let cfg: Value = serde_json::from_str(include_str!("../campaigns/kaggle.json")).unwrap();
    base["chambers"] = cfg["chambers"].clone();
    base
}

#[test]
fn a_cave_island_starts_skill_free_and_its_report_measures_the_way_back() {
    let fx = fixture("cave");
    let home = fx.0.join("islands").join("kaggle-cave");
    let home_s = home.to_string_lossy().to_string();
    let seed = call("cave", json!({ "action": "seed", "seed": 4 })).unwrap();
    let adam = call("genesis", json!({ "home": home_s, "base": kaggle_base(), "cave": 4 })).unwrap();
    assert_eq!(adam["h"], seed["h"]);
    let z: Genome = serde_json::from_value(seed["z"].clone()).unwrap();
    assert_eq!(z.complexity_cost(), 0);
    let report = call("cave", json!({ "action": "report", "seed": 4, "home": home_s })).unwrap();
    assert_eq!(report["rediscovered"], json!(false));
    assert_eq!(report["d_cave"], seed["d"]);
    assert_eq!(report["steps_from_cave"], seed["steps"]);
    // An island that did not start in the cave is refused, not misreported.
    let plain = fx.0.join("islands").join("plain").to_string_lossy().to_string();
    call("genesis", json!({ "home": plain, "base": kaggle_base() })).unwrap();
    let err = call("cave", json!({ "action": "report", "home": plain })).unwrap_err();
    assert_eq!(err["d"]["reason"], json!("island_not_started_in_cave"));
    // `simulate` prices the rehearsal over the private holdout manifest.
    #[cfg(feature = "core-fixtures")]
    {
        let sim = call("cave", json!({ "action": "simulate", "seed": 0, "noise": 0.0 })).unwrap();
        assert_eq!(sim["final_distance"]["total"], json!(0));
    }
}

#[test]
#[cfg(feature = "core-fixtures")]
fn challenge_writes_a_valid_candidate_suite_and_never_the_versioned_one() {
    let fx = fixture("challenge");
    let home = fx.0.join("islands").join("kaggle").to_string_lossy().to_string();
    let out = fx.0.join("candidate.json");
    let c = call(
        "challenge",
        json!({ "home": home, "k": 4, "out": out.to_string_lossy() }),
    )
    .unwrap();
    // No adversarial runs yet: every trap is unexplored and nothing is proposed.
    assert_eq!(c["runs"], json!(0));
    assert!(c["proposals"].as_array().unwrap().is_empty());
    let written = AdvSuite::load(&out).unwrap();
    assert_eq!(written.cases.len(), 12);
    let err = call(
        "challenge",
        json!({ "home": home, "out": "agents/parlamento/campaigns/adv_cases.json" }),
    )
    .unwrap_err();
    assert_eq!(err["d"]["reason"], json!("would_overwrite_versioned_suite"));
    assert_eq!(call("challenge", json!({ "home": home, "k": 9 })).unwrap_err()["e"], json!("E_INPUT"));
}

#[test]
fn the_ratchet_ranker_uses_culture_and_falls_back_without_it() {
    let fx = fixture("ratchet");
    let home = fx.0.join("islands").join("kaggle").to_string_lossy().to_string();
    let culture = fx.0.join("culture.json").to_string_lossy().to_string();
    let base = kaggle_base();
    call("genesis", json!({ "home": home, "base": base })).unwrap();
    let propose = |seed: u64| {
        call(
            "propose",
            json!({ "home": home, "base": base, "seed": seed, "n": 1, "ranker": "ratchet", "culture": culture }),
        )
        .unwrap()
    };
    let kids = propose(1);
    assert_eq!(kids[0]["ranker_fallback"], json!("no_culture"));
    // Culture that strongly favours one mechanism.
    std::fs::write(
        &culture,
        json!({ "v": 1, "islands": { "other": { "obs": 40, "effects": {
            "flip+:logic-colosseum@president": { "n": 40, "sum": 20.0, "wins": 30, "losses": 2 }
        } } } })
        .to_string(),
    )
    .unwrap();
    let kids = propose(2);
    assert_eq!(kids[0]["ranker"], json!("ratchet"));
    assert!(kids[0].get("ranker_fallback").is_none());
    let shown = call("ratchet", json!({ "action": "show", "culture": culture })).unwrap();
    assert_eq!(shown["islands"]["other"], json!(40));
    // Distilling an island without paired runs adds nothing and keeps the file as it was.
    let d = call("ratchet", json!({ "action": "distill", "home": home, "culture": culture })).unwrap();
    assert_eq!((d["island"].clone(), d["obs"].clone()), (json!("kaggle"), json!(0)));
    assert_eq!(
        call("propose", json!({ "home": home, "base": base, "seed": 3, "ranker": "ratchet", "guided": false }))
            .unwrap_err()["e"],
        json!("E_INPUT")
    );
}
