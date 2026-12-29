//! `Plan 045` T43-04b / T43-05a: the read-only `score` op and the selectable `propose` ranker.
//! One test per concern; the tensor scenarios share one test because they set process env vars.
#![cfg(feature = "core-fixtures")]

use std::path::{Path, PathBuf};

use darwin_core::budget::Mode;
use darwin_core::holdout::HoldoutManifest;
use parlamento::interfaces::darwin::dispatch;
use serde_json::{json, Value};

fn base() -> Value {
    serde_json::from_str(include_str!("../baml_src/catalog.json")).unwrap()
}

fn manifest() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.parlamento/holdout/manifest.toml")
}

fn sealed_case() -> String {
    HoldoutManifest::load(&manifest()).unwrap().sealed_test_cases(Mode::Behavioral)[0]
        .id
        .clone()
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> (Fixture, String) {
    let dir = std::env::temp_dir().join(format!("darwin-t45-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.join("home").to_string_lossy().to_string();
    (Fixture(dir), home)
}

fn call(home: &str, op: &str, mut args: Value) -> Result<Value, Value> {
    args["op"] = json!(op);
    args["home"] = json!(home);
    args["base"] = base();
    dispatch(&args).map_err(|fault| fault.to_json())
}

fn genesis(home: &str) -> String {
    call(home, "genesis", json!({})).unwrap()["h"].as_str().unwrap().to_string()
}

fn write_runs(home: &str, rows: &[Value]) {
    let body: String = rows.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(Path::new(home).join("runs.jsonl"), body).unwrap();
}

fn run(h: &str, case: &str, ok: bool) -> Value {
    json!({
        "h": h, "m": "behavioral", "case": case, "hn": "kaggle", "pf": "proxy",
        "tok": 12_000, "ok": ok, "repo": "repo_dev_x"
    })
}

fn lineage(home: &str) -> String {
    std::fs::read_to_string(Path::new(home).join("lineage.jsonl")).unwrap()
}

#[test]
fn propose_defaults_to_random_without_the_plan14_gate_and_rejects_conflicts() {
    let (_f, home) = fixture("default");
    genesis(&home);
    let kids = call(&home, "propose", json!({ "seed": 3, "n": 1 })).unwrap();
    assert!(kids[0].get("ranker").is_none(), "default path is the old random one");
    let fault = call(&home, "propose", json!({ "seed": 4, "n": 1, "ranker": "bandit", "guided": false }))
        .unwrap_err();
    assert_eq!(fault["e"], "E_INPUT");
    let fault = call(&home, "propose", json!({ "seed": 4, "n": 1, "ranker": "oracle" })).unwrap_err();
    assert_eq!(fault["e"], "E_INPUT");
    // Without enough behavioral history, the bandit keeps its gate.
    let fault = call(&home, "propose", json!({ "seed": 5, "n": 1, "guided": true })).unwrap_err();
    assert_eq!(fault["e"], "E_CONSIST");
}

#[test]
fn score_is_read_only_and_ignores_sealed_runs_and_excluded_fossils() {
    let (_f, home) = fixture("score");
    let adam = genesis(&home);
    let kid = call(&home, "propose", json!({ "seed": 1, "n": 1 })).unwrap()[0]["h"]
        .as_str()
        .unwrap()
        .to_string();
    let dev = vec![run(&adam, "beh-dev-a", true), run(&kid, "beh-dev-a", false)];
    write_runs(&home, &dev);
    let before = lineage(&home);
    let args = json!({ "hs": [adam, kid], "exclude": [kid], "manifest": manifest() });
    let clean = call(&home, "score", args.clone()).unwrap();
    assert_eq!(lineage(&home), before, "score never writes the lineage");
    assert_eq!(clean.as_array().unwrap().len(), 2);

    // A sealed run does not move the fit.
    let mut with_sealed = dev.clone();
    with_sealed.push(run(&adam, &sealed_case(), false));
    write_runs(&home, &with_sealed);
    assert_eq!(call(&home, "score", args.clone()).unwrap(), clean);

    // The excluded genome's fossil entry does not leak into its own score.
    write_runs(&home, &dev);
    let fossil = json!({ "v": serde_json::from_str::<Value>(lineage(&home).lines().last().unwrap()).unwrap(), "by": adam, "f": null });
    std::fs::write(Path::new(&home).join("fossils.jsonl"), format!("{fossil}\n")).unwrap();
    assert_eq!(call(&home, "score", args).unwrap(), clean);
}

const FAKE: &str = r#"
import json, os, sys, time
req = json.load(sys.stdin)
mode = os.environ.get("FAKE_MODE", "ok")
cap = os.environ.get("FAKE_CAPTURE")
if cap:
    open(cap, "w").write(json.dumps(req))
if mode == "sleep":
    time.sleep(5)
hs = [k["h"] for k in req["brood"]]
if mode == "foreign":
    hs[0] = "f" * 64
if mode == "fail":
    print(json.dumps({"e": "E_LIMIT"})); sys.exit(2)
p = 1.5 if mode == "bad_p" else 0.5
print(json.dumps({"scores": [{"h": h, "p": p - i * 0.01} for i, h in enumerate(hs)]}))
"#;

#[test]
fn tensor_ranker_validates_the_child_and_falls_back() {
    let (f, home) = fixture("tensor");
    let repo = f.0.join("repo");
    std::fs::create_dir_all(repo.join("scripts/darwin-tensor")).unwrap();
    std::fs::write(repo.join("scripts/darwin-tensor/rank.py"), FAKE).unwrap();
    let ckpt = f.0.join("ckpt.pt");
    std::fs::write(&ckpt, b"weights").unwrap();
    let capture = f.0.join("stdin.json");
    std::env::set_var("DARWIN_TENSOR_PY", "python3");
    std::env::set_var("DARWIN_TENSOR_TIMEOUT_MS", "1500");
    std::env::set_var("FAKE_CAPTURE", &capture);

    let adam = genesis(&home);
    write_runs(&home, &[run(&adam, "beh-dev-a", true), run(&adam, &sealed_case(), false)]);
    let args = |seed: u64| {
        json!({
            "seed": seed, "n": 1, "ranker": "tensor", "repo": repo, "checkpoint": ckpt,
            "manifest": manifest()
        })
    };

    std::env::set_var("FAKE_MODE", "ok");
    let kids = call(&home, "propose", args(10)).unwrap();
    assert_eq!(kids[0]["ranker"], "tensor");
    assert_eq!(kids[0]["ckpt_sha256"].as_str().unwrap().len(), 64);
    let sent = std::fs::read_to_string(&capture).unwrap();
    assert!(!sent.contains(&sealed_case()), "sealed cases never reach the child");
    assert!(sent.contains("beh-dev-a"));

    for (mode, reason) in [("sleep", "timeout"), ("foreign", "foreign_hash"), ("bad_p", "bad_p"), ("fail", "exit")] {
        std::env::set_var("FAKE_MODE", mode);
        let kids = call(&home, "propose", args(20 + reason.len() as u64)).unwrap();
        assert_eq!(kids[0]["ranker_fallback"], reason, "mode {mode}");
        // One behavioral run is below the plan 014 gate, so the fallback is random, not bandit.
        assert_eq!(kids[0]["ranker"], "random");
    }

    // No Dev runs at all: Rust refuses before spawning anything.
    write_runs(&home, &[run(&adam, &sealed_case(), false)]);
    std::env::set_var("FAKE_MODE", "ok");
    let kids = call(&home, "propose", args(40)).unwrap();
    assert_eq!(kids[0]["ranker_fallback"], "no_dev_runs");
}

#[test]
fn candidate_operator_matches_the_training_row_code() {
    use darwin_core::fitness::Run;
    use darwin_core::genome_v2::AgentGenome;
    use darwin_core::mutate::Variant;
    use darwin_core::surrogate::{export_features, genome_features_with_context, op_tag};

    let (_f, home) = fixture("opcode");
    genesis(&home);
    let kid = call(&home, "propose", json!({ "seed": 2, "n": 1 })).unwrap()[0]["h"]
        .as_str()
        .unwrap()
        .to_string();
    let v: Variant = lineage(&home)
        .lines()
        .map(|l| serde_json::from_str::<Variant>(l).unwrap())
        .find(|v| v.h == kid)
        .unwrap();
    let r: Run = serde_json::from_value(run(&kid, "beh-dev-a", true)).unwrap();
    let row = export_features("parlamento", std::slice::from_ref(&v), &[], &[r]).unwrap()[0].to_vec();
    let op = op_tag(&v.o[0]);
    let serve = genome_features_with_context(&AgentGenome::from_v1(v.z.clone()), v.g, op, v.p.len(), 0.2, 0.0);
    assert_eq!(row[2], serve[2]);
    assert!(row[2] > 0.0, "a real operator, not the unknown code");
}
