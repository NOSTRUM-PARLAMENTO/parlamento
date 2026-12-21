use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use darwin_core::archive::PARETO_MAX_CELLS;
use darwin_core::budget::{self, BudgetLimits, Ledger, Mode, MIN_PROFILE_TOKENS, PRICING_TABLE_VERSION};
use darwin_core::fitness::{
    compare_fitness, reject_sealed_runs, same_variant, score, score_dev_only, Run,
};
use darwin_core::gates::{
    check_plan14_gate, require_promotion_case_count, EVOLVE_BLOCK_MAX_CHARS, PROMOTE_MIN_CASES,
};
use darwin_core::genome::Genome;
use darwin_core::genome_v2::{AgentGenome, GenomeAdapter, MetaLocus, ParlamentoAdapter};
use darwin_core::guard::{self, CATALOG};
use darwin_core::holdout::{self, HoldoutManifest, DEFAULT_MANIFEST};
use darwin_core::mutate::{brood, Rng, Variant};
use darwin_core::store::{GuardReject, RejectReason, Store, DEFAULT_FOSSIL_CAP};
use darwin_core::surrogate::{
    export_features_with_rejects, genome_features, propose_guided, ContextualBandit, Surrogate,
};
use darwin_core::trajectory::curate_trajectories_with_repos;
use darwin_core::{Code, Fault, Res};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::workspace::catalog;

pub const HOME_ENV: &str = "DARWIN_HOME";
pub const CAP_ENV: &str = "DARWIN_FOSSIL_CAP";

fn input(what: &str) -> Fault {
    Fault::new(Code::Input, json!({ "at": what }))
}

fn arg<T: DeserializeOwned>(args: &Value, key: &str) -> Res<Option<T>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => serde_json::from_value(raw.clone())
            .or_else(|err| match raw {
                // Some MCP clients send untyped properties as strings ("3", "true").
                Value::String(text) => match serde_json::from_str::<Value>(text) {
                    Ok(parsed @ (Value::Number(_) | Value::Bool(_))) => {
                        serde_json::from_value(parsed)
                    }
                    _ => Err(err),
                },
                _ => Err(err),
            })
            .map(Some)
            .map_err(|_| input(key)),
    }
}

fn need<T: DeserializeOwned>(args: &Value, key: &str) -> Res<T> {
    arg(args, key)?.ok_or_else(|| input(key))
}

fn store_dir(args: &Value) -> Res<PathBuf> {
    Ok(arg::<String>(args, "home")?
        .or_else(|| {
            std::env::var(HOME_ENV)
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(".runs")
                .join("darwin")
        }))
}

fn store(args: &Value) -> Res<Store> {
    let home = store_dir(args)?;
    let cap = std::env::var(CAP_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_FOSSIL_CAP);
    Store::open(&home, cap)
}

/// An explicit `repo` keeps tests and agents off the process-wide working directory.
fn repo(args: &Value) -> Res<PathBuf> {
    if let Some(path) = arg::<String>(args, "repo")? {
        return Ok(PathBuf::from(path));
    }
    let cwd = std::env::current_dir().map_err(|e| Fault::new(Code::Io, e.to_string()))?;
    catalog::find_repo(&cwd).map_err(|e| Fault::new(Code::Io, e))
}

fn git(repo: &Path, args: &[&str]) -> Res<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .map_err(|e| Fault::new(Code::Git, e.to_string()))?;
    if !out.status.success() {
        return Err(Fault::new(Code::Git, json!({ "args": args })));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn reference(args: &Value) -> Res<String> {
    Ok(arg::<String>(args, "ref")?.unwrap_or_else(|| "main".into()))
}

/// The genome Parliament runs on: the catalog at `ref` (default `main`), or an inline `base` for offline use.
fn base(args: &Value) -> Res<Value> {
    if let Some(inline) = arg::<Value>(args, "base")? {
        return Ok(inline);
    }
    let text = git(
        &repo(args)?,
        &["show", &format!("{}:{CATALOG}", reference(args)?)],
    )?;
    serde_json::from_str(&text).map_err(|_| Fault::new(Code::Genome, json!({ "at": CATALOG })))
}

fn viable<'a>(base: &'a Value, fossils: &'a BTreeSet<String>) -> impl Fn(&Genome) -> bool + 'a {
    move |z: &Genome| {
        !fossils.contains(&z.hash())
            && z.express(base)
                .map(|phenotype| catalog::parse_catalog(&phenotype.to_string()).is_ok())
                .unwrap_or(false)
    }
}

fn variant(store: &Store, h: &str) -> Res<Variant> {
    store
        .find(h)?
        .ok_or_else(|| Fault::new(Code::Unknown, json!({ "h": h })))
}

fn champion(store: &Store) -> Res<Variant> {
    let living = store.living()?;
    let mut runs = Vec::new();
    for v in &living {
        runs.extend(store.runs(&v.h)?);
    }
    let best = score(&runs)
        .into_iter()
        .find_map(|f| living.iter().find(|v| v.h == f.h).cloned());
    best.or_else(|| living.into_iter().next())
        .ok_or_else(|| Fault::new(Code::Unknown, json!({ "h": "champion" })))
}

/// Single entry point for CLI and MCP. Input and output are compact JSON for agents.
pub fn dispatch(args: &Value) -> Res<Value> {
    let op: String = need(args, "op")?;
    match op.as_str() {
        "genesis" => {
            let (z, _) = Genome::read(&base(args)?)?;
            let adam = Variant::genesis(z);
            store(args)?.born(std::slice::from_ref(&adam))?;
            Ok(json!({ "h": adam.h, "g": 0 }))
        }
        "propose" => {
            let n: usize = arg(args, "n")?.unwrap_or(1);
            if n == 0 || n > budget::MAX_N {
                return Err(Fault::new(
                    Code::Budget,
                    json!({ "n": n, "max_n": budget::MAX_N }),
                ));
            }
            let base = base(args)?;
            let (_, niche) = Genome::read(&base)?;
            let store = store(args)?;
            let parent = match arg::<String>(args, "p")? {
                Some(h) => variant(&store, &h)?,
                None => champion(&store)?,
            };
            let mate = match arg::<String>(args, "mate")? {
                Some(h) => Some(variant(&store, &h)?),
                None => None,
            };
            let seed: u64 = need(args, "seed")?;
            let guided: bool = arg(args, "guided")?.unwrap_or(false);
            let fossil_hashes = store.fossil_hashes()?;
            if guided {
                let all_runs = store.all_runs()?;
                let living = store.living()?;
                let fossils = store.fossils()?;
                let rejects = store.guard_rejects()?;
                let rows =
                    export_features_with_rejects("parlamento", &living, &fossils, &all_runs, &rejects)?;
                let mut model = ContextualBandit::default();
                model.fit(&rows);
                let pool_n = (n * 3).min(9);
                let pool = brood(
                    &parent,
                    mate.as_ref(),
                    &niche,
                    seed,
                    pool_n,
                    &viable(&base, &fossil_hashes),
                )?;
                let scored_input: Vec<(AgentGenome, [f64; 6])> = pool
                    .iter()
                    .map(|v| {
                        let op = v
                            .o
                            .first()
                            .map(|o| format!("{o:?}").to_ascii_lowercase())
                            .unwrap_or_else(|| "mutate".to_string());
                        let g2 = AgentGenome::from_v1(v.z.clone());
                        let feat = genome_features(&g2, v.g, &op);
                        (g2, feat)
                    })
                    .collect();
                let eps = arg::<f64>(args, "epsilon")?.unwrap_or(0.15);
                let chosen = propose_guided(&all_runs, &model, scored_input, n, eps, seed)?;
                let chosen_hashes: Vec<String> = chosen.iter().map(|(g, _)| g.hash()).collect();
                let kids: Vec<Variant> = pool
                    .into_iter()
                    .filter(|v| chosen_hashes.contains(&v.h))
                    .collect();
                store.born(&kids)?;
                return Ok(json!(kids
                    .iter()
                    .map(|v| json!({ "h": v.h, "p": v.p, "g": v.g, "o": v.o, "guided": true }))
                    .collect::<Vec<_>>()));
            }
            let kids = brood(
                &parent,
                mate.as_ref(),
                &niche,
                seed,
                n,
                &viable(&base, &fossil_hashes),
            )?;
            store.born(&kids)?;
            Ok(json!(kids
                .iter()
                .map(|v| json!({ "h": v.h, "p": v.p, "g": v.g, "o": v.o }))
                .collect::<Vec<_>>()))
        }
        "plan" => {
            let mode: Mode = need(args, "m")?;
            let (n, k): (usize, usize) = (need(args, "n")?, need(args, "k")?);
            let tok: u64 = arg(args, "tok")?.unwrap_or(0);
            let explicit: bool = arg(args, "explicit")?.unwrap_or(false);
            match arg::<String>(args, "h")? {
                Some(h) if mode == Mode::Behavioral && k > budget::MAX_K => {
                    if n != 1 {
                        return Err(Fault::new(Code::Budget, json!({ "n": n, "max_n": 1 })));
                    }
                    let store = store(args)?;
                    variant(&store, &h)?;
                    let (plan, c) = budget::widen(&h, &store.runs(&h)?, k, tok, explicit)?;
                    let mut out = json!(plan);
                    out["c"] = json!(c);
                    Ok(out)
                }
                _ => Ok(json!(budget::plan(mode, n, k, tok, explicit)?)),
            }
        }
        "evaluate" => {
            let h: String = need(args, "h")?;
            let mut runs: Vec<Run> = need(args, "runs")?;
            if runs.is_empty() {
                return Err(input("runs"));
            }
            same_variant(&h, &runs)?;
            let store = store(args)?;
            let seats = match store.find(&h)? {
                Some(var) => var.z.seats,
                None => {
                    let Some(z) = arg::<AgentGenome>(args, "z")? else {
                        return Err(Fault::new(Code::Unknown, json!({ "h": h })));
                    };
                    if z.hash() != h {
                        return Err(Fault::new(Code::Hash, json!({ "want": h, "got": z.hash() })));
                    }
                    if !z.is_valid() {
                        return Err(Fault::new(Code::Slot, json!({ "at": "z" })));
                    }
                    let base = base(args)?;
                    let adapter = ParlamentoAdapter;
                    if !adapter.validate(&z, &base) {
                        return Err(Fault::new(Code::Viable, json!({ "h": h })));
                    }
                    let phenotype = adapter.express(&z, &base)?;
                    let breaches =
                        guard::check_adapter(&adapter, &[CATALOG.to_string()], &base, &phenotype);
                    if !breaches.is_empty() {
                        let rej: Vec<GuardReject> = breaches
                            .iter()
                            .map(|b| GuardReject {
                                h: h.clone(),
                                parent_id: None,
                                reason: RejectReason::from_breach_code(b.e),
                                at: Some(b.at.clone()),
                                rejected_diff: format!("guard_breach:{}", b.at),
                            })
                            .collect();
                        let _ = store.record_guard_rejects(&rej);
                        return Err(Fault::new(Code::Slot, json!({ "at": "z", "b": breaches })));
                    }
                    z.seats
                }
            };
            let manifest = load_holdout(args)?;
            if runs.iter().any(|r| r.m == Mode::Behavioral) {
                if !arg::<bool>(args, "explicit")?.unwrap_or(false) {
                    return Err(Fault::new(Code::Explicit, json!({ "m": Mode::Behavioral })));
                }
                budget::charge(&runs)?;
            }
            for r in &runs {
                if let Some(m) = &manifest {
                    if r.m == Mode::Behavioral {
                        m.validate_case(&r.case, Mode::Behavioral)?;
                    }
                }
                holdout::validate_drift(r, &seats, manifest.is_some())?;
            }
            let graph_gate = evaluate_graph_gate(args, &mut runs);
            store.record(&runs)?;
            let mut out = json!({ "h": h, "n": store.runs(&h)?.len() });
            if let Some((ok, gh, rsh, wh)) = graph_gate {
                out["check_ok"] = json!(ok);
                if let Some(v) = gh {
                    out["graph_hash"] = json!(v);
                }
                if let Some(v) = rsh {
                    out["rules_source_hash"] = json!(v);
                }
                if let Some(v) = wh {
                    out["wasm_hash"] = json!(v);
                }
            }
            Ok(out)
        }
        "select" => {
            let a: String = need(args, "a")?;
            let b: String = need(args, "b")?;
            if a == b {
                return Err(input("b"));
            }
            let store = store(args)?;
            let runs_a = store.runs(&a)?;
            let runs_b = store.runs(&b)?;
            if runs_a.is_empty() || runs_b.is_empty() {
                return Err(input("runs"));
            }
            let mut runs = runs_a.clone();
            runs.extend(runs_b.clone());
            let ranked = match load_holdout(args)? {
                Some(manifest) => score_dev_only(&runs, &manifest)?,
                None => score(&runs),
            };
            if compare_fitness(&ranked[0], &ranked[1]) == Ordering::Equal {
                return Ok(json!({ "tie": true, "f": ranked }));
            }
            let (win, lose) = (&ranked[0], &ranked[1]);
            let loser_var = store.find(&lose.h)?;
            let (win_runs, lose_runs) = if win.h == a {
                (&runs_a, &runs_b)
            } else {
                (&runs_b, &runs_a)
            };
            let mode_tag = |m: Mode| match m {
                Mode::Replay => "replay",
                Mode::Behavioral => "behavioral",
            };
            let mut win_by_key: BTreeMap<(u8, &str), &Run> = BTreeMap::new();
            for r in win_runs {
                win_by_key.insert((if r.m == Mode::Replay { 0 } else { 1 }, r.case.as_str()), r);
            }
            let mut lose_by_key: BTreeMap<(u8, &str), &Run> = BTreeMap::new();
            for r in lose_runs {
                lose_by_key.insert((if r.m == Mode::Replay { 0 } else { 1 }, r.case.as_str()), r);
            }
            let mut reg = Vec::new();
            for (key, lr) in lose_by_key {
                if lr.ok {
                    if let Some(wr) = win_by_key.get(&key) {
                        if !wr.ok {
                            reg.push(format!("{}:{}", mode_tag(lr.m), lr.case));
                        }
                    }
                }
            }
            store.extinct_with_reg(&lose.h, &win.h, Some(lose.clone()), reg.clone())?;
            let (parent_id, rejected_diff) = match loser_var {
                Some(ref v) => (
                    v.p.first().cloned(),
                    serde_json::to_string(&v.o).unwrap_or_else(|_| "[]".to_string()),
                ),
                None => (None, "[]".to_string()),
            };
            store.record_guard_reject(GuardReject {
                h: lose.h.clone(),
                parent_id,
                reason: RejectReason::from_fitness_regression(win, lose),
                at: Some(format!("select:vs:{}", win.h)),
                rejected_diff,
            })?;
            Ok(json!({ "w": win.h, "l": lose.h, "reg": reg, "f": ranked }))
        }
        "express" => {
            let h: String = need(args, "h")?;
            Ok(variant(&store(args)?, &h)?.z.express(&base(args)?)?)
        }
        "guard" => {
            let repo = repo(args)?;
            let base = base(args)?;
            let text = std::fs::read_to_string(repo.join(CATALOG))
                .map_err(|e| Fault::new(Code::Io, e.to_string()))?;
            let candidate: Value = serde_json::from_str(&text)
                .map_err(|_| Fault::new(Code::Genome, json!({ "at": CATALOG })))?;
            let adapter = ParlamentoAdapter;
            let breaches = guard::check_adapter(
                &adapter,
                &changed(&repo, &reference(args)?)?,
                &base,
                &candidate,
            );
            Ok(json!({ "ok": breaches.is_empty(), "b": breaches }))
        }
        "promote" => promote(args),
        "replay" => replay_op(args),
        "archive" => archive_op(args),
        "campaign" => campaign_op(args),
        "export-features" => export_features_op(args),
        "curate-trajectories" => curate_trajectories_op(args),
        "ledger" => ledger_op(args),
        "verify-lineage" => Ok(json!(store(args)?.verify_lineage_integrity()?)),
        "rejects" => {
            let limit: usize = arg(args, "limit")?.unwrap_or(50);
            let rejects = store(args)?.guard_rejects()?;
            let skip = rejects.len().saturating_sub(limit);
            Ok(json!(rejects.into_iter().skip(skip).collect::<Vec<_>>()))
        }
        "fossils" => {
            let limit: usize = arg(args, "limit")?.unwrap_or(20);
            let fossils = store(args)?.fossils()?;
            let skip = fossils.len().saturating_sub(limit);
            Ok(json!(fossils
                .iter()
                .skip(skip)
                .map(|f| json!({ "h": f.v.h, "g": f.v.g, "by": f.by, "f": f.f, "reg": f.reg }))
                .collect::<Vec<_>>()))
        }
        _ => Err(input("op")),
    }
}

type GraphGateResult = (bool, Option<String>, Option<String>, Option<String>);

fn evaluate_graph_gate(args: &Value, runs: &mut [Run]) -> Option<GraphGateResult> {
    let repo_path = repo(args).ok()?;
    if !repo_path.join(".parlamento").join("manifest.toml").is_file() {
        return None;
    }
    match crate::engine::graph_ops::check_project(&repo_path, &[]) {
        Ok(report) => {
            for r in runs.iter_mut() {
                if r.graph_hash.is_none() {
                    r.graph_hash = Some(report.graph_hash.clone());
                }
                if r.rules_source_hash.is_none() {
                    r.rules_source_hash = Some(report.rules_source_hash.clone());
                }
                if r.wasm_hash.is_none() {
                    r.wasm_hash = Some(report.wasm_hash.clone());
                }
                if !report.ok {
                    r.cf = r.cf.saturating_add(report.failed.max(1) as u32);
                }
            }
            Some((
                report.ok,
                Some(report.graph_hash),
                Some(report.rules_source_hash),
                Some(report.wasm_hash),
            ))
        }
        Err(_) => {
            let manifest = parlamento_graph::load_manifest(&repo_path).ok();
            let gh = manifest.as_ref().map(|m| m.graph_hash.clone());
            let rsh = manifest.as_ref().map(|m| m.rules_source_hash.clone());
            let wh = manifest.as_ref().map(|m| m.wasm_hash.clone());
            for r in runs.iter_mut() {
                if r.graph_hash.is_none() {
                    r.graph_hash = gh.clone();
                }
                if r.rules_source_hash.is_none() {
                    r.rules_source_hash = rsh.clone();
                }
                if r.wasm_hash.is_none() {
                    r.wasm_hash = wh.clone();
                }
                r.cf = r.cf.saturating_add(1);
            }
            Some((false, gh, rsh, wh))
        }
    }
}

fn changed(repo: &Path, reference: &str) -> Res<Vec<String>> {
    let tracked = git(repo, &["diff", "--name-only", reference])?;
    let untracked = git(repo, &["ls-files", "--others", "--exclude-standard"])?;
    Ok(tracked
        .lines()
        .chain(untracked.lines())
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect())
}

/// Writes the phenotype into the working tree, gates the full diff against `ref` and restores
/// the previous catalog if any breach appears. It never commits and never merges: the PR goes through Inquisitor.
fn promote(args: &Value) -> Res<Value> {
    let h: String = need(args, "h")?;
    let reference = reference(args)?;
    let base = base(args)?;
    let store = store(args)?;
    if store.fossil_hashes()?.contains(&h) {
        return Err(Fault::new(
            Code::Viable,
            json!({ "h": h, "reason": "fossil_promotion_forbidden" }),
        ));
    }
    let var = variant(&store, &h)?;
    let parent_id = var.p.first().cloned();
    let phenotype = var.z.express(&base)?;
    if catalog::parse_catalog(&phenotype.to_string()).is_err() {
        return Err(Fault::new(Code::Viable, json!({ "h": h })));
    }
    let repo = repo(args)?;
    let manifest_path = repo.join(DEFAULT_MANIFEST);
    if manifest_path.is_file() {
        let manifest = HoldoutManifest::load(&manifest_path)?;
        let beh_count = manifest.cases_by_mode(Mode::Behavioral).len();
        require_promotion_case_count(beh_count)?;
    }
    let path = repo.join(CATALOG);
    let previous =
        std::fs::read_to_string(&path).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
    let text = serde_json::to_string_pretty(&phenotype)
        .map_err(|e| Fault::new(Code::Io, e.to_string()))?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
    let adapter = ParlamentoAdapter;
    let breaches = guard::check_adapter(&adapter, &changed(&repo, &reference)?, &base, &phenotype);
    if !breaches.is_empty() {
        std::fs::write(&path, previous).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        let rej: Vec<GuardReject> = breaches
            .iter()
            .map(|b| GuardReject {
                h: h.clone(),
                parent_id: parent_id.clone(),
                reason: RejectReason::from_breach_code(b.e),
                at: Some(b.at.clone()),
                rejected_diff: format!("promote_breach:{}", b.at),
            })
            .collect();
        let _ = store.record_guard_rejects(&rej);
        return Ok(json!({ "ok": false, "h": h, "b": breaches }));
    }
    Ok(json!({
        "ok": true,
        "h": h,
        "next": [
            { "tool": "parlamento_start", "with": "binary built from main", "track": "plenary_colosseum_if_risk>=10" },
            { "tool": "git_pr_open_or_update", "confirm": "human" }
        ],
        "merge": "forbidden"
    }))
}

fn archive_op(args: &Value) -> Res<Value> {
    let action = arg::<String>(args, "action")?.unwrap_or_else(|| "status".into());
    let store = store(args)?;
    let mut archive = store.load_archive()?;
    match action.as_str() {
        "status" => Ok(json!(archive.summary())),
        "gates" => {
            let runs = store.all_runs()?;
            let plan14 = check_plan14_gate(&runs);
            Ok(json!({
                "plan_014": plan14,
                "plan_015_evolve_block": {
                    "max_chars": EVOLVE_BLOCK_MAX_CHARS,
                    "requires_phase_b": true
                }
            }))
        }
        "frontier" => {
            let target: usize = arg(args, "target")?.unwrap_or(PARETO_MAX_CELLS);
            let cells: Vec<Value> = archive
                .pareto_frontier(target)
                .into_iter()
                .map(|e| {
                    json!({
                        "cell": e.cell,
                        "coord": e.coord,
                        "h": e.h,
                        "ef": e.f.ef,
                        "el": e.f.el
                    })
                })
                .collect();
            Ok(json!({ "cells": cells, "summary": archive.summary() }))
        }
        "illuminate" => {
            let mode: Mode = arg(args, "m")?.unwrap_or(Mode::Replay);
            if mode == Mode::Behavioral && !arg::<bool>(args, "explicit")?.unwrap_or(false) {
                return Err(Fault::new(Code::Explicit, json!({ "m": Mode::Behavioral })));
            }
            let genome: AgentGenome = need(args, "z")?;
            if !genome.is_valid() {
                return Err(Fault::new(Code::Slot, json!({ "at": "z" })));
            }
            let h = genome.hash();
            if store.fossil_hashes()?.contains(&h) {
                return Err(Fault::new(
                    Code::Viable,
                    json!({ "h": h, "reason": "fossil_illumination_forbidden" }),
                ));
            }
            let all_runs = store.all_runs()?;
            if !all_runs.iter().any(|r| r.h == h && r.m == mode) {
                return Err(input("runs"));
            }
            let pool: Vec<Run> = match mode {
                Mode::Replay => all_runs
                    .into_iter()
                    .filter(|r| r.m == Mode::Replay)
                    .collect(),
                Mode::Behavioral => all_runs,
            };
            if let Some(manifest) = load_holdout(args)? {
                reject_sealed_runs(&pool, &manifest)?;
            }
            let fitness = score(&pool)
                .into_iter()
                .find(|f| f.h == h)
                .ok_or_else(|| input("runs"))?;
            let parent_id = store.find(&h)?.and_then(|v| v.p.first().cloned());
            let inserted = match mode {
                Mode::Replay => archive.insert_replay_with_parent(genome, fitness, parent_id),
                Mode::Behavioral => {
                    archive.insert_behavioral_with_parent(genome, fitness, parent_id)
                }
            };
            store.save_archive(&archive)?;
            Ok(json!({ "inserted": inserted, "summary": archive.summary() }))
        }
        "propose_v2" => {
            let n: usize = arg(args, "n")?.unwrap_or(1);
            if n == 0 || n > budget::MAX_N {
                return Err(Fault::new(
                    Code::Budget,
                    json!({ "n": n, "max_n": budget::MAX_N }),
                ));
            }
            let seed: u64 = need(args, "seed")?;
            let base = base(args)?;
            let adapter = ParlamentoAdapter;
            let (seed_genome, niche) = adapter.read(&base)?;
            let meta = arg::<MetaLocus>(args, "meta")?
                .unwrap_or_default()
                .clamped();
            let fossils = store.fossil_hashes()?;
            let mut rng = Rng::new(seed);
            let mut out: Vec<AgentGenome> = Vec::new();
            for _ in 0..128 {
                if out.len() == n {
                    break;
                }
                let parent = archive
                    .pick_parent(&meta, &mut rng)
                    .map(|e| e.z.clone())
                    .unwrap_or_else(|| seed_genome.clone());
                let cross_roll = (rng.below(100) as f64) / 100.0;
                let candidate = if cross_roll < meta.cross_rate && archive.replay.len() >= 2 {
                    archive
                        .pick_parent(&meta, &mut rng)
                        .and_then(|mate| parent.cross_v2(&mate.z, &mut rng))
                        .or_else(|| parent.mutate_v2(&niche, &mut rng))
                } else {
                    parent.mutate_v2(&niche, &mut rng)
                };
                if let Some(child) = candidate {
                    let h = child.hash();
                    if !fossils.contains(&h)
                        && adapter.validate(&child, &base)
                        && !out.iter().any(|existing| existing.hash() == h)
                    {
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
            Ok(json!(out
                .into_iter()
                .map(|z| json!({ "h": z.hash(), "z": z }))
                .collect::<Vec<_>>()))
        }
        _ => Err(input("action")),
    }
}

fn load_holdout(args: &Value) -> Res<Option<HoldoutManifest>> {
    if let Some(explicit_path) = arg::<String>(args, "manifest")? {
        return HoldoutManifest::load(Path::new(&explicit_path)).map(Some);
    }
    let has_inline_base = args.get("base").is_some_and(|v| !v.is_null());
    let has_explicit_repo = args.get("repo").is_some_and(|v| !v.is_null());
    if has_inline_base && !has_explicit_repo {
        return Ok(None);
    }
    let Ok(repo_path) = repo(args) else {
        return Ok(None);
    };
    let default_path = repo_path.join(DEFAULT_MANIFEST);
    if default_path.is_file() {
        HoldoutManifest::load(&default_path).map(Some)
    } else {
        Ok(None)
    }
}

/// Deterministic 0-token replay executor (`Plan 013` D13-06a): runs real
/// `express` + `ParlamentoAdapter::validate` + `guard::check_adapter` + `parlamento check`
/// across registered `replay` cases in `.parlamento/holdout/manifest.toml`.
fn replay_op(args: &Value) -> Res<Value> {
    let manifest = match arg::<String>(args, "manifest")? {
        Some(path) => HoldoutManifest::load(Path::new(&path))?,
        None => HoldoutManifest::load(&repo(args)?.join(DEFAULT_MANIFEST))?,
    };
    let cases = manifest.cases_by_mode(Mode::Replay);
    if cases.is_empty() {
        return Err(Fault::new(
            Code::Case,
            json!({ "mode": "replay", "reason": "no_replay_cases" }),
        ));
    }
    let base = base(args)?;
    let store = store(args)?;
    let targets: Vec<(String, AgentGenome)> = if let Some(z) = arg::<AgentGenome>(args, "z")? {
        if !z.is_valid() {
            return Err(Fault::new(Code::Slot, json!({ "at": "z" })));
        }
        let h = z.hash();
        if let Some(want_h) = arg::<String>(args, "h")? {
            if want_h != h {
                return Err(Fault::new(Code::Hash, json!({ "want": want_h, "got": h })));
            }
        }
        vec![(h, z)]
    } else {
        let variants: Vec<Variant> = match arg::<String>(args, "h")? {
            Some(h) => vec![variant(&store, &h)?],
            None => {
                let living = store.living()?;
                if living.is_empty() {
                    return Err(Fault::new(Code::Unknown, json!({ "h": "living" })));
                }
                living
            }
        };
        variants
            .into_iter()
            .map(|v| (v.h, AgentGenome::from_v1(v.z)))
            .collect()
    };
    let adapter = ParlamentoAdapter;
    let mut batch: Vec<Run> = Vec::with_capacity(targets.len() * cases.len());
    for (h, v2) in &targets {
        let expressed = adapter.express(v2, &base);
        let valid = expressed
            .as_ref()
            .is_ok_and(|p| catalog::parse_catalog(&p.to_string()).is_ok())
            && adapter.validate(v2, &base);
        let gf = match &expressed {
            Ok(phenotype) => {
                guard::check_adapter(&adapter, &[CATALOG.to_string()], &base, phenotype).len()
                    as u32
            }
            Err(_) => 1,
        };
        let (seat_name, seat) = v2
            .seats
            .get_key_value("lower_house")
            .or_else(|| v2.seats.iter().next())
            .ok_or_else(|| Fault::new(Code::Genome, json!({ "h": h })))?;
        for c in &cases {
            batch.push(Run {
                h: h.clone(),
                m: Mode::Replay,
                case: c.id.clone(),
                hn: seat.harness.clone(),
                pf: "replay".to_string(),
                tok: 0,
                ok: valid && gf == 0,
                win: false,
                gf,
                rr: 0,
                ip: 0,
                cf: 0,
                graph_hash: None,
                rules_source_hash: None,
                wasm_hash: None,
                model: Some(seat.model.clone()),
                family: Some(seat.family.clone()),
                seat: Some(seat_name.clone()),
                cov: if valid && gf == 0 { 1.0 } else { 0.0 },
                amp: 1,
                judge_model: None,
                judge_family: None,
            });
        }
    }
    let graph_gate = evaluate_graph_gate(args, &mut batch);
    store.record(&batch)?;
    let all = store.all_runs()?;
    let mut out = json!({
        "variants": targets.len(),
        "cases": cases.len(),
        "recorded": batch.len(),
        "total_runs": all.len(),
        "gate": check_plan14_gate(&all),
    });
    if let Some((ok, gh, rsh, wh)) = graph_gate {
        out["check_ok"] = json!(ok);
        if let Some(v) = gh {
            out["graph_hash"] = json!(v);
        }
        if let Some(v) = rsh {
            out["rules_source_hash"] = json!(v);
        }
        if let Some(v) = wh {
            out["wasm_hash"] = json!(v);
        }
    }
    Ok(out)
}

/// Explicit behavioral campaign planner (`Plan 023` DK-06):
/// - Rejects without `explicit: true` (`E_EXPLICIT`).
/// - Enforces `DK-04` USD cents + weekly subscription ledger precheck and `DARWIN_HALT`.
/// - Generates minimal-profile (~3,668 tok) prompt specs with cross-family Anthropic/Google judge.
/// - NEVER executes LLM calls automatically.
fn campaign_op(args: &Value) -> Res<Value> {
    if !arg::<bool>(args, "explicit")?.unwrap_or(false) {
        return Err(Fault::new(Code::Explicit, json!({ "op": "campaign" })));
    }
    let manifest = match arg::<String>(args, "manifest")? {
        Some(path) => HoldoutManifest::load(Path::new(&path))?,
        None => HoldoutManifest::load(&repo(args)?.join(DEFAULT_MANIFEST))?,
    };
    let seed_only = arg::<bool>(args, "seed_k5")?.unwrap_or(true);
    let cases: Vec<_> = if seed_only {
        manifest.seed_k5_cases()
    } else {
        manifest.cases_by_mode(Mode::Behavioral)
    };
    if cases.is_empty() {
        return Err(Fault::new(
            Code::Case,
            json!({ "mode": "behavioral", "reason": "no_behavioral_cases" }),
        ));
    }
    let use_batch = arg::<bool>(args, "batch")?.unwrap_or(true);
    let model = arg::<String>(args, "model")?.unwrap_or_else(|| "claude-sonnet-5-5".to_string());
    let candidate_family = if model.to_ascii_lowercase().contains("gemini") {
        "Google"
    } else {
        "Anthropic"
    };
    let (judge_model, judge_family) = if candidate_family == "Anthropic" {
        ("gemini-4-neon", "Google")
    } else {
        ("claude-sonnet-5-5", "Anthropic")
    };
    let est_in_tok = (cases.len() as u64) * MIN_PROFILE_TOKENS;
    let est_out_tok = (cases.len() as u64) * 600;
    let est_cents = budget::estimate_cost_cents(&model, est_in_tok, est_out_tok, use_batch);
    let est_sub_tok = if arg::<bool>(args, "subscription")?.unwrap_or(true) {
        est_in_tok + est_out_tok
    } else {
        0
    };
    let campaign_id = arg::<String>(args, "campaign_id")?.unwrap_or_else(|| "phase1".to_string());
    let month = arg::<String>(args, "month")?.unwrap_or_else(|| "2026-12".to_string());
    let week = arg::<String>(args, "week")?.unwrap_or_else(|| "2026-W50".to_string());
    let limits = BudgetLimits::default();
    let ledger = Ledger::open(&store_dir(args)?)?;
    ledger.precheck(&limits, &campaign_id, &month, &week, est_cents, est_sub_tok)?;

    let prompts: Vec<Value> = cases
        .iter()
        .map(|c| {
            json!({
                "case_id": c.id,
                "task_type": c.task_type,
                "risk": c.risk,
                "profile": "min",
                "est_tok": MIN_PROFILE_TOKENS,
                "candidate_model": model,
                "candidate_family": candidate_family,
                "judge_model": judge_model,
                "judge_family": judge_family,
                "prompt": format!("[min] Caso {}: {} (track esperado: {}, max {} palabras)",
                    c.id,
                    c.description,
                    c.expected_track.as_deref().unwrap_or("committee"),
                    c.max_summary_words.unwrap_or(200)
                )
            })
        })
        .collect();

    Ok(json!({
        "op": "campaign",
        "executed_llm_calls": 0,
        "batch": use_batch,
        "pricing_version": PRICING_TABLE_VERSION,
        "cases": cases.len(),
        "est_cents": est_cents,
        "est_sub_tok": est_sub_tok,
        "weekly_projection_check_after": 5,
        "promote_min_cases": PROMOTE_MIN_CASES,
        "prompts": prompts
    }))
}

/// Exports tabular features from `lineage.jsonl`, `runs.jsonl`, `fossils.jsonl`, and `guard_rejects.jsonl` (`D14-01` + `MC-B2`).
fn export_features_op(args: &Value) -> Res<Value> {
    let agent = arg::<String>(args, "agent")?.unwrap_or_else(|| "parlamento".to_string());
    let store = store(args)?;
    let living = store.living()?;
    let fossils = store.fossils()?;
    let runs = store.all_runs()?;
    let rejects = store.guard_rejects()?;
    let rows = export_features_with_rejects(&agent, &living, &fossils, &runs, &rejects)?;
    if let Some(out_path) = arg::<String>(args, "out")? {
        let mut text = String::new();
        for row in &rows {
            let line =
                serde_json::to_string(row).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
            text.push_str(&line);
            text.push('\n');
        }
        std::fs::write(&out_path, text).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        return Ok(json!({
            "rows": rows.len(),
            "guard_rejects_total": rejects.len(),
            "out": out_path,
            "guard_clean": true
        }));
    }
    Ok(json!({
        "rows": rows.len(),
        "guard_rejects_total": rejects.len(),
        "guard_clean": true,
        "sample": rows.iter().take(5).collect::<Vec<_>>()
    }))
}

/// Curates anonymized `(source_repo_hash, genome_before, diff_op, genome_after, outcome)` trajectories (`D15-01` + `MC-S0`).
fn curate_trajectories_op(args: &Value) -> Res<Value> {
    let schema = arg::<String>(args, "agent_schema")?.unwrap_or_else(|| "parlamento-v2".to_string());
    let store = store(args)?;
    let living = store.living()?;
    let fossils = store.fossils()?;
    let runs = store.all_runs()?;
    let mut repo_by_case = BTreeMap::new();
    if let Some(manifest) = load_holdout(args)? {
        for c in manifest.cases {
            if let Some(repo) = c.source_repo_hash {
                if !repo.trim().is_empty() {
                    repo_by_case.insert(c.id, repo);
                }
            }
        }
    }
    let pairs = curate_trajectories_with_repos(&schema, &living, &fossils, &runs, &repo_by_case)?;
    if let Some(out_path) = arg::<String>(args, "out")? {
        let mut text = String::new();
        for pair in &pairs {
            let line =
                serde_json::to_string(pair).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
            text.push_str(&line);
            text.push('\n');
        }
        std::fs::write(&out_path, text).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        return Ok(json!({ "pairs": pairs.len(), "out": out_path, "guard_clean": true }));
    }
    Ok(json!({ "pairs": pairs.len(), "guard_clean": true, "sample": pairs.iter().take(5).collect::<Vec<_>>() }))
}

/// Reports USD cents and subscription token ledger status (`Plan 023` DK-04).
fn ledger_op(args: &Value) -> Res<Value> {
    let ledger = Ledger::open(&store_dir(args)?)?;
    let entries = ledger.entries()?;
    let total_cents: u64 = entries
        .iter()
        .filter(|e| !e.rejected)
        .map(|e| e.cost_cents)
        .sum();
    let total_sub_tok: u64 = entries
        .iter()
        .filter(|e| !e.rejected)
        .map(|e| e.sub_tok)
        .sum();
    let rejected_attempts = entries.iter().filter(|e| e.rejected).count();
    let halted = budget::check_halt().is_err();
    Ok(json!({
        "entries": entries.len(),
        "rejected_attempts": rejected_attempts,
        "total_cents": total_cents,
        "total_sub_tok": total_sub_tok,
        "limits": BudgetLimits::default(),
        "pricing_version": PRICING_TABLE_VERSION,
        "halted": halted
    }))
}
