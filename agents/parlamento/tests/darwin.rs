use std::path::{Path, PathBuf};
use std::process::Command;

use parlamento::interfaces::darwin::dispatch;
use serde_json::{json, Value};

fn base() -> Value {
    serde_json::from_str(include_str!("../baml_src/catalog.json")).unwrap()
}

fn call(home: &str, op: &str, mut args: Value) -> Result<Value, Value> {
    args["op"] = json!(op);
    args["home"] = json!(home);
    args["base"] = base();
    dispatch(&args).map_err(|fault| fault.to_json())
}

fn runs(h: &str, tok: u64, gf: u32) -> Value {
    json!([
        { "h": h, "m": "replay", "case": "c1", "hn": "claude", "pf": "min", "tok": tok, "ok": true, "gf": gf },
        { "h": h, "m": "replay", "case": "c2", "hn": "claude", "pf": "min", "tok": tok, "ok": true }
    ])
}

#[test]
fn darwin_runs_a_full_generation_without_an_llm() {
    let dir = std::env::temp_dir().join(format!("darwin-cycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.to_string_lossy().to_string();

    let adam = call(&home, "genesis", json!({})).unwrap()["h"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(call(&home, "genesis", json!({})).unwrap()["h"], json!(adam));

    let kids = call(&home, "propose", json!({ "seed": 42, "n": 2 })).unwrap();
    let kid = kids[0]["h"].as_str().unwrap().to_string();
    assert_eq!(kids.as_array().unwrap().len(), 2);
    assert_eq!(kids[0]["p"], json!([adam]));

    let fault = call(
        &home,
        "evaluate",
        json!({ "h": adam, "runs": runs(&kid, 1, 0) }),
    )
    .unwrap_err();
    assert_eq!(fault["e"], "E_HASH");

    call(
        &home,
        "evaluate",
        json!({ "h": adam, "runs": runs(&adam, 9_000, 0) }),
    )
    .unwrap();
    call(
        &home,
        "evaluate",
        json!({ "h": kid, "runs": runs(&kid, 10, 1) }),
    )
    .unwrap();
    let verdict = call(&home, "select", json!({ "a": adam, "b": kid })).unwrap();
    assert_eq!(verdict["w"], json!(adam));
    assert_eq!(verdict["l"], json!(kid));

    let fossils = call(&home, "fossils", json!({})).unwrap();
    assert_eq!(fossils[0]["h"], json!(kid));
    assert_eq!(fossils[0]["by"], json!(adam));

    let phenotype = call(&home, "express", json!({ "h": adam })).unwrap();
    assert_eq!(phenotype, base());
}

#[test]
fn darwin_refuses_unrequested_or_oversized_behavioral_batches() {
    let home = std::env::temp_dir()
        .join(format!("darwin-budget-{}", std::process::id()))
        .to_string_lossy()
        .to_string();
    let fault = call(&home, "plan", json!({ "m": "behavioral", "n": 3, "k": 5 })).unwrap_err();
    assert_eq!(fault["e"], "E_EXPLICIT");
    let fault = call(
        &home,
        "plan",
        json!({ "m": "behavioral", "n": 3, "k": 6, "explicit": true }),
    )
    .unwrap_err();
    assert_eq!(fault["e"], "E_BUDGET");
    let plan = call(
        &home,
        "plan",
        json!({ "m": "behavioral", "n": 3, "k": 5, "explicit": true }),
    )
    .unwrap();
    assert_eq!(plan["tok"], 55_020);
    let fault = call(&home, "propose", json!({ "seed": 1, "n": 4 })).unwrap_err();
    assert_eq!(fault["e"], "E_BUDGET");
}

#[test]
fn darwin_accepts_numbers_and_booleans_sent_as_text_by_mcp_clients() {
    let home = std::env::temp_dir()
        .join(format!("darwin-text-args-{}", std::process::id()))
        .to_string_lossy()
        .to_string();
    let typed = call(&home, "plan", json!({ "m": "replay", "n": 3, "k": 5 })).unwrap();
    let text = call(&home, "plan", json!({ "m": "replay", "n": "3", "k": "5" })).unwrap();
    assert_eq!(text, typed);
    assert_eq!(text["runs"], 15);
    let explicit = call(
        &home,
        "plan",
        json!({ "m": "behavioral", "n": "1", "k": "5", "explicit": "true" }),
    )
    .unwrap();
    assert_eq!(explicit["m"], "behavioral");
    for bad in ["-1", "x", "3.5"] {
        let fault = call(&home, "plan", json!({ "m": "replay", "n": bad, "k": 5 })).unwrap_err();
        assert_eq!(fault, json!({ "e": "E_INPUT", "d": { "at": "n" } }));
    }
    call(&home, "genesis", json!({})).unwrap();
    let fault = call(&home, "propose", json!({ "seed": "7", "p": "2026" })).unwrap_err();
    assert_eq!(fault["e"], "E_UNKNOWN", "a numeric string hash stays a String");
}

fn seed(h: &str, oks: &[bool], gf: u32) -> Value {
    json!(oks
        .iter()
        .enumerate()
        .map(|(i, ok)| json!({
            "h": h, "m": "behavioral", "case": format!("s{i}"), "hn": "claude", "pf": "min",
            "tok": 3_000, "ok": ok, "gf": if i == 0 { gf } else { 0 }
        }))
        .collect::<Vec<_>>())
}

#[test]
fn darwin_widens_the_holdout_only_after_k5_consistency() {
    let dir = Fixture::new("darwin-consist");
    let home = dir.0.to_string_lossy().to_string();
    let adam = call(&home, "genesis", json!({})).unwrap()["h"]
        .as_str()
        .unwrap()
        .to_string();
    let kids: Vec<String> = call(&home, "propose", json!({ "seed": 5, "n": 3 }))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["h"].as_str().unwrap().to_string())
        .collect();
    let evidence = [
        (&adam, seed(&adam, &[true, true, true, true, false], 0)),
        (&kids[0], seed(&kids[0], &[true; 4], 0)),
        (&kids[1], seed(&kids[1], &[true; 5], 1)),
        (
            &kids[2],
            seed(&kids[2], &[true, true, true, false, false], 0),
        ),
    ];
    for (h, runs) in &evidence {
        call(
            &home,
            "evaluate",
            json!({ "h": h, "runs": runs, "explicit": true }),
        )
        .unwrap();
    }
    let widen = |h: &str, n: usize, k: usize, explicit: bool| {
        call(
            &home,
            "plan",
            json!({ "m": "behavioral", "h": h, "n": n, "k": k, "explicit": explicit }),
        )
    };

    let plan = widen(&adam, 1, 10, true).unwrap();
    assert_eq!((&plan["k"], &plan["tok"]), (&json!(10), &json!(36_680)));
    assert_eq!((&plan["c"]["k"], &plan["c"]["a"]), (&json!(5), &json!(0.8)));

    assert_eq!(widen(&adam, 1, 10, false).unwrap_err()["e"], "E_EXPLICIT");
    assert_eq!(widen(&adam, 2, 10, true).unwrap_err()["e"], "E_BUDGET");
    assert_eq!(widen(&adam, 1, 28, true).unwrap_err()["e"], "E_BUDGET");
    assert_eq!(widen("nope", 1, 10, true).unwrap_err()["e"], "E_UNKNOWN");

    let few = widen(&kids[0], 1, 10, true).unwrap_err();
    assert_eq!(
        (&few["e"], &few["d"]["k"]),
        (&json!("E_CONSIST"), &json!(4))
    );
    let dirty = widen(&kids[1], 1, 10, true).unwrap_err();
    assert_eq!(
        (&dirty["e"], &dirty["d"]["el"]),
        (&json!("E_CONSIST"), &json!(false))
    );
    let weak = widen(&kids[2], 1, 10, true).unwrap_err();
    assert_eq!(
        (&weak["e"], &weak["d"]["a"]),
        (&json!("E_CONSIST"), &json!(0.6))
    );

    assert_eq!(widen(&kids[0], 3, 5, true).unwrap()["runs"], 15);
}

const CATALOG: &str = "agents/parlamento/baml_src/catalog.json";
const FROZEN: &str = "agents/parlamento/baml_src/parlamento.baml";

/// A temporary directory removed on drop, even when an assertion panics.
struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        wipe(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        wipe(&self.0);
    }
}

/// Git marks its objects read-only, which blocks `remove_dir_all` on Windows.
fn wipe(dir: &Path) {
    fn writable(path: &Path) {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(path, perms);
        if meta.is_dir() {
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                writable(&entry.path());
            }
        }
    }
    writable(dir);
    let _ = std::fs::remove_dir_all(dir);
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn op(shared: &Value, op: &str, extra: Value) -> Value {
    let mut args = shared.clone();
    args["op"] = json!(op);
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    dispatch(&args).unwrap()
}

/// A repository on `main` with the shipped catalog and one immutable file, plus a Darwin home
/// holding Adam and one mutated child. Returns the fixture, the args every call shares and the child.
fn promotion(name: &str) -> (Fixture, Value, String) {
    let dir = Fixture::new(name);
    let repo = dir.0.join("repo");
    std::fs::create_dir_all(repo.join("agents/parlamento/baml_src")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.email", "me@dakuar.com"),
        ("user.name", "Darwin Test"),
        ("core.autocrlf", "false"),
        ("commit.gpgsign", "false"),
    ] {
        git(&repo, &["config", key, value]);
    }
    std::fs::write(repo.join(CATALOG), include_str!("../baml_src/catalog.json")).unwrap();
    std::fs::write(repo.join(FROZEN), "// frozen fixture\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "seed"]);

    let shared = json!({
        "home": dir.0.join("home").to_string_lossy(),
        "repo": repo.to_string_lossy(),
    });
    op(&shared, "genesis", json!({}));
    let kid = op(&shared, "propose", json!({ "seed": 42, "n": 1 }))[0]["h"]
        .as_str()
        .unwrap()
        .to_string();
    (dir, shared, kid)
}

#[test]
fn promote_writes_the_phenotype_and_never_commits_or_merges() {
    let (dir, shared, kid) = promotion("darwin-promote-ok");
    let repo = dir.0.join("repo");
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let out = op(&shared, "promote", json!({ "h": kid }));
    assert_eq!(out["ok"], true);
    assert_eq!(out["merge"], "forbidden");
    assert_eq!(out["h"], json!(kid));

    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(CATALOG)).unwrap()).unwrap();
    assert_eq!(written, op(&shared, "express", json!({ "h": kid })));
    assert_ne!(written, base());
    assert_eq!(op(&shared, "guard", json!({}))["ok"], true);

    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&repo, &["rev-list", "--count", "--all"]), "1");
    assert_eq!(git(&repo, &["branch", "--format=%(refname:short)"]), "main");
    assert_eq!(
        git(&repo, &["status", "--porcelain"]),
        format!("M {CATALOG}")
    );
}

#[test]
fn promote_rejects_changes_outside_the_allowlist_and_restores_the_catalog() {
    for (path, code) in [(FROZEN, "E_IMMUTABLE"), ("README.md", "E_ALLOW")] {
        let (dir, shared, kid) = promotion(&format!("darwin-promote-{code}"));
        let repo = dir.0.join("repo");
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let previous = std::fs::read(repo.join(CATALOG)).unwrap();
        std::fs::write(repo.join(path), "stray change\n").unwrap();

        let out = op(&shared, "promote", json!({ "h": kid }));
        assert_eq!(out["ok"], false, "{path}");
        assert_eq!(out["b"], json!([{ "e": code, "at": path }]), "{path}");
        assert!(out.get("next").is_none());
        assert_eq!(
            std::fs::read(repo.join(CATALOG)).unwrap(),
            previous,
            "{path}"
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    }
}

#[test]
fn archive_propose_v2_illuminate_frontier_and_requires_explicit_for_behavioral() {
    let dir = Fixture::new("darwin-archive-op");
    let shared = json!({
        "home": dir.0.join("home").to_string_lossy(),
        "base": base(),
    });

    let status0 = op(&shared, "archive", json!({ "action": "status" }));
    assert_eq!(status0["grid_size"], 81);
    assert_eq!(status0["replay_filled"], 0);

    let kids = op(
        &shared,
        "archive",
        json!({ "action": "propose_v2", "seed": 77, "n": 3 }),
    );
    let list = kids.as_array().unwrap();
    assert_eq!(list.len(), 3);

    // Record replay runs for all 3 variants first so score() computes population min-max ef.
    for (idx, item) in list.iter().enumerate() {
        let h = item["h"].as_str().unwrap();
        let tok = 8_000 - (idx as u64) * 3_000;
        let _ = op(
            &shared,
            "evaluate",
            json!({
                "h": h,
                "z": item["z"],
                "runs": [{
                    "h": h, "m": "replay", "case": "rep-01",
                    "hn": "claude", "pf": "replay",
                    "tok": tok, "ok": true, "win": false,
                    "gf": 0, "rr": 0, "ip": 0
                }]
            }),
        );
    }
    let mut inserted_count = 0usize;
    for item in list {
        let h = item["h"].as_str().unwrap();
        let ill = op(
            &shared,
            "archive",
            json!({
                "action": "illuminate",
                "m": "replay",
                "z": item["z"],
                // Forged `f` must be ignored by DH-03.
                "f": {
                    "h": h,
                    "el": false,
                    "a": 1.0,
                    "w": 1.0,
                    "ef": 1.0,
                    "tok": 0.0,
                    "n": 99
                }
            }),
        );
        if ill["inserted"] == true {
            inserted_count += 1;
        }
    }
    assert!(inserted_count >= 1);

    let frontier = op(&shared, "archive", json!({ "action": "frontier", "target": 5 }));
    let frontier_cells = frontier["cells"].as_array().unwrap();
    assert!(!frontier_cells.is_empty());
    // DH-03: population min-max normalization means the most expensive variant has ef < 1.0.
    assert!(
        frontier_cells
            .iter()
            .any(|c| c["ef"].as_f64().unwrap_or(1.0) < 1.0)
            || frontier_cells.len() == 1
    );

    // Behavioral illumination without explicit=true must fail with E_EXPLICIT.
    let mut beh_args = shared.clone();
    beh_args["op"] = json!("archive");
    beh_args["action"] = json!("illuminate");
    beh_args["m"] = json!("behavioral");
    beh_args["z"] = list[0]["z"].clone();
    beh_args["f"] = json!({
        "h": list[0]["h"],
        "el": true,
        "a": 0.9,
        "w": 0.8,
        "ef": 0.7,
        "tok": 4000.0,
        "n": 5
    });
    let fault = dispatch(&beh_args).unwrap_err();
    assert_eq!(fault.to_json()["e"], "E_EXPLICIT");
}

#[test]
#[cfg(feature = "core-fixtures")]
fn d13_02_and_d13_06a_evaluate_enforces_case_and_drift_and_replay_is_idempotent() {
    let dir = Fixture::new("darwin-holdout-replay");
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.parlamento/holdout/manifest.toml");
    let shared = json!({
        "home": dir.0.join("home").to_string_lossy(),
        "base": base(),
        "manifest": manifest_path.to_string_lossy(),
    });
    let adam = op(&shared, "genesis", json!({}))["h"]
        .as_str()
        .unwrap()
        .to_string();

    // Unregistered behavioral case -> E_CASE.
    let mut bad_case = shared.clone();
    bad_case["op"] = json!("evaluate");
    bad_case["h"] = json!(adam);
    bad_case["explicit"] = json!(true);
    bad_case["runs"] = json!([{
        "h": adam, "m": "behavioral", "case": "operative-unregistered",
        "hn": "claude", "model": "Opus 5.5", "family": "Anthropic", "seat": "lower_house",
        "pf": "min", "tok": 3668, "ok": true
    }]);
    assert_eq!(dispatch(&bad_case).unwrap_err().to_json()["e"], "E_CASE");

    // Drifted model on registered behavioral case -> E_DRIFT.
    let mut bad_drift = bad_case.clone();
    bad_drift["runs"] = json!([{
        "h": adam, "m": "behavioral", "case": "beh-k5-01-cache-invalidation",
        "hn": "claude", "model": "Wrong Model", "family": "Anthropic", "seat": "lower_house",
        "pf": "min", "tok": 3668, "ok": true
    }]);
    assert_eq!(dispatch(&bad_drift).unwrap_err().to_json()["e"], "E_DRIFT");

    // Deterministic replay at 0 tokens is idempotent.
    let rep1 = op(&shared, "replay", json!({ "h": adam }));
    let rep2 = op(&shared, "replay", json!({ "h": adam }));
    assert!(rep1["cases"].as_u64().unwrap() >= 26);
    assert_eq!(rep1["total_runs"], rep2["total_runs"]);
}

#[test]
fn dh01_dh02_dh03_select_tie_paired_regressions_and_no_fossil_resurrection() {
    let dir = Fixture::new("darwin-adv-int");
    let shared = json!({
        "home": dir.0.join("home").to_string_lossy(),
        "base": base(),
    });
    let adam = op(&shared, "genesis", json!({}))["h"]
        .as_str()
        .unwrap()
        .to_string();
    let kids = op(&shared, "propose", json!({ "seed": 21, "n": 2 }));
    let k0 = kids[0]["h"].as_str().unwrap().to_string();
    let k1 = kids[1]["h"].as_str().unwrap().to_string();

    // Identical replay runs -> select MUST report tie=true and extinguish neither.
    for h in [&k0, &k1] {
        op(
            &shared,
            "evaluate",
            json!({
                "h": h,
                "runs": [{
                    "h": h, "m": "replay", "case": "rep-01",
                    "hn": "claude", "pf": "replay", "tok": 0, "ok": true
                }]
            }),
        );
    }
    let tied = op(&shared, "select", json!({ "a": k0, "b": k1 }));
    assert_eq!(tied["tie"], true);
    assert!(tied["f"].is_array());
    assert_eq!(op(&shared, "fossils", json!({})).as_array().unwrap().len(), 0);

    // Give k0 behavioral win on c1, fail on c2; k1 fails c1, passes c2 -> k0 wins with paired reg on c2.
    op(
        &shared,
        "evaluate",
        json!({
            "h": k0,
            "explicit": true,
            "runs": [
                { "h": k0, "m": "behavioral", "case": "c1", "hn": "claude", "pf": "min", "tok": 4000, "ok": true, "win": true },
                { "h": k0, "m": "behavioral", "case": "c2", "hn": "claude", "pf": "min", "tok": 4000, "ok": false, "win": false }
            ]
        }),
    );
    op(
        &shared,
        "evaluate",
        json!({
            "h": k1,
            "explicit": true,
            "runs": [
                { "h": k1, "m": "behavioral", "case": "c1", "hn": "claude", "pf": "min", "tok": 4000, "ok": false, "win": false },
                { "h": k1, "m": "behavioral", "case": "c2", "hn": "claude", "pf": "min", "tok": 4000, "ok": true, "win": false }
            ]
        }),
    );
    let sel = op(&shared, "select", json!({ "a": k0, "b": k1 }));
    assert_eq!(sel["w"], k0);
    assert_eq!(sel["l"], k1);
    assert_eq!(sel["reg"], json!(["behavioral:c2"]));

    // DH-01: re-proposing with the exact same seed must NEVER resurrect extinct k1.
    let retry = op(&shared, "propose", json!({ "p": adam, "seed": 21, "n": 2 }));
    let retry_hashes: Vec<&str> = retry
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["h"].as_str().unwrap())
        .collect();
    assert!(!retry_hashes.contains(&k1.as_str()));

    // Round-2 Destroyer fix: promote must refuse an extinct fossil.
    let mut promote_fossil = shared.clone();
    promote_fossil["op"] = json!("promote");
    promote_fossil["h"] = json!(k1);
    assert_eq!(dispatch(&promote_fossil).unwrap_err().to_json()["e"], "E_VIABLE");
}
