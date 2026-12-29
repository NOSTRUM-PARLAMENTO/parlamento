//! Deterministic trajectory curation, anonymization (`Plan 015` D15-01), and
//! leak-proof repository-grouped partitioning (`Plan 035` MC-S0).
//! Produces `(agent_schema, case_id, source_repo_hash, genome_before, diff_op, genome_after, fitness_delta, outcome)`
//! pairs audited with `parlamento-guard` (`0` secrets, `0` PII, `0` private project names).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::budget::contains_api_key_pattern;
use crate::fitness::{score, Run};
use crate::mutate::Variant;
use crate::perturb::{is_adversarial_case_id, SYNTHETIC_PREFIX};
use crate::store::Fossil;
use crate::surrogate::scalar_fitness;
use crate::{Code, Fault, Res};

/// Minimum distinct real repositories required in `sealed_test` before starting `MC-C1` (`Plan 035` MC-S0).
pub const SEALED_TEST_MIN_REPOS: usize = 10;

/// Returns true if a `source_repo_hash` is a transitional `case:` fallback (cannot satisfy `SEALED_TEST_MIN_REPOS`, `Plan 037` L0-02).
pub fn is_fallback_repo_hash(repo: &str) -> bool {
    repo.trim().starts_with("case:")
}

/// Returns true if a `TrajectoryPair` originates from synthetic perturbations (`S4-PERTURB`, `Plan 037` L0-06).
pub fn is_synthetic_pair(pair: &TrajectoryPair) -> bool {
    pair.source_repo_hash.trim().starts_with(SYNTHETIC_PREFIX)
        || pair.case_id.as_deref().is_some_and(is_adversarial_case_id)
}

/// SFT training record emitted by `curate-trajectories --format sft` (`Plan 037` L0-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SftRecord {
    pub agent_schema: String,
    pub source_repo_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    pub prompt: String,
    pub chosen: String,
    pub cell: Option<u8>,
    pub guard_rejects: u32,
}

/// DPO preference record emitted by `curate-trajectories --format dpo` (`Plan 037` L0-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DpoRecord {
    pub agent_schema: String,
    pub source_repo_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    pub prompt: String,
    pub chosen: String,
    pub rejected: String,
    pub cell: Option<u8>,
    pub guard_rejects: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrajectoryOutcome {
    Winner,
    Fossil,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrajectoryPair {
    pub agent_schema: String,
    /// Optional case identifier associated with the transition (`MC-S0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    /// Mandatory repository hash for disjoint partitioning (`MC-S0`), with transitional `case_id` fallback.
    pub source_repo_hash: String,
    pub genome_before: String,
    pub diff_op: String,
    pub genome_after: String,
    pub fitness_delta: f64,
    pub outcome: TrajectoryOutcome,
}

/// Disjoint 4-way trajectory partitions (`Plan 035` MC-S0).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TrajectoryPartitions {
    pub dev_train: Vec<TrajectoryPair>,
    pub dev_cal: Vec<TrajectoryPair>,
    pub dev_select: Vec<TrajectoryPair>,
    pub sealed_test: Vec<TrajectoryPair>,
}

/// Deterministic anonymized transitional fallback when historical data lacks an explicit `source_repo_hash`.
pub fn fallback_source_repo_hash(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    format!("case:{}", crate::hex_encode(&digest[..8]))
}

fn resolve_repo_hash(
    case_id: Option<&str>,
    genome_after: &str,
    repo_by_case: &BTreeMap<String, String>,
) -> String {
    if let Some(cid) = case_id {
        if let Some(repo) = repo_by_case
            .get(cid)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            return repo.to_string();
        }
        return fallback_source_repo_hash(cid);
    }
    fallback_source_repo_hash(genome_after)
}

/// Curates and anonymizes evolutionary transitions from `living`, `fossils`, and `runs`.
/// Uses transitional `case_id` fallback for `source_repo_hash`; for explicit repo hashes use
/// [`curate_trajectories_with_repos`].
pub fn curate_trajectories(
    agent_schema: &str,
    living: &[Variant],
    fossils: &[Fossil],
    runs: &[Run],
) -> Res<Vec<TrajectoryPair>> {
    curate_trajectories_with_repos(agent_schema, living, fossils, runs, &BTreeMap::new())
}

/// Curates and anonymizes evolutionary transitions with explicit `case_id -> source_repo_hash` mapping (`MC-S0`).
/// Every emitted JSON line is verified with `parlamento-guard` + API-key redaction checks;
/// any leak aborts with `Code::Leak` so 0 tainted records can ever be exported.
pub fn curate_trajectories_with_repos(
    agent_schema: &str,
    living: &[Variant],
    fossils: &[Fossil],
    runs: &[Run],
    repo_by_case: &BTreeMap<String, String>,
) -> Res<Vec<TrajectoryPair>> {
    let ranked = score(runs);
    let score_by_h: BTreeMap<&str, f64> = ranked
        .iter()
        .map(|f| (f.h.as_str(), scalar_fitness(f)))
        .collect();
    let case_by_h: BTreeMap<&str, &str> = runs
        .iter()
        .map(|r| (r.h.as_str(), r.case.as_str()))
        .collect();

    let mut pairs = Vec::new();
    for v in living {
        if let Some(parent_h) = v.p.first() {
            let before_s = score_by_h.get(parent_h.as_str()).copied().unwrap_or(0.0);
            let after_s = score_by_h.get(v.h.as_str()).copied().unwrap_or(0.0);
            let case_id = case_by_h.get(v.h.as_str()).copied();
            let source_repo_hash = resolve_repo_hash(case_id, &v.h, repo_by_case);
            pairs.push(TrajectoryPair {
                agent_schema: agent_schema.to_string(),
                case_id: case_id.map(str::to_string),
                source_repo_hash,
                genome_before: parent_h.clone(),
                diff_op: v
                    .o
                    .first()
                    .map(|op| format!("{op:?}").to_ascii_lowercase())
                    .unwrap_or_else(|| "mutate".to_string()),
                genome_after: v.h.clone(),
                fitness_delta: after_s - before_s,
                outcome: TrajectoryOutcome::Winner,
            });
        }
    }
    for f in fossils {
        if let Some(parent_h) = f.v.p.first() {
            let before_s = score_by_h.get(parent_h.as_str()).copied().unwrap_or(0.0);
            let after_s = f
                .f
                .as_ref()
                .map(scalar_fitness)
                .or_else(|| score_by_h.get(f.v.h.as_str()).copied())
                .unwrap_or(0.0);
            let case_id = case_by_h.get(f.v.h.as_str()).copied();
            let source_repo_hash = resolve_repo_hash(case_id, &f.v.h, repo_by_case);
            pairs.push(TrajectoryPair {
                agent_schema: agent_schema.to_string(),
                case_id: case_id.map(str::to_string),
                source_repo_hash,
                genome_before: parent_h.clone(),
                diff_op: f
                    .v
                    .o
                    .first()
                    .map(|op| format!("{op:?}").to_ascii_lowercase())
                    .unwrap_or_else(|| "mutate".to_string()),
                genome_after: f.v.h.clone(),
                fitness_delta: after_s - before_s,
                outcome: TrajectoryOutcome::Fossil,
            });
        }
    }

    for pair in &pairs {
        let line = serde_json::to_string(pair).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return Err(Fault::new(
                Code::Leak,
                json!({ "at": "curate_trajectories", "genome_after": pair.genome_after }),
            ));
        }
    }
    Ok(pairs)
}

/// Deterministic 4-way split (`dev_train / dev_cal / dev_select / sealed_test`) grouped by
/// `source_repo_hash` with at least `SEALED_TEST_MIN_REPOS` (10) distinct real repos in `sealed_test` (`MC-S0`, `L0-02`, `L0-06`).
/// - `synthetic:*` pairs are confined exclusively to `dev_train` and never count toward repo minimums.
/// - Transitional `case:*` fallback hashes are never placed in `sealed_test` and never satisfy `SEALED_TEST_MIN_REPOS`.
pub fn partition_trajectories(pairs: &[TrajectoryPair], seed: u64) -> Res<TrajectoryPartitions> {
    let mut by_repo: BTreeMap<&str, Vec<TrajectoryPair>> = BTreeMap::new();
    let mut synthetic_train: Vec<TrajectoryPair> = Vec::new();
    let mut repo_of_case: BTreeMap<&str, &str> = BTreeMap::new();

    for pair in pairs {
        let repo = pair.source_repo_hash.trim();
        if repo.is_empty() {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "partition_trajectories", "reason": "empty_source_repo_hash" }),
            ));
        }
        if is_synthetic_pair(pair) {
            synthetic_train.push(pair.clone());
            continue;
        }
        if let Some(cid) = pair
            .case_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(&prev_repo) = repo_of_case.get(cid) {
                if prev_repo != repo {
                    return Err(Fault::new(
                        Code::Leak,
                        json!({
                            "at": "partition_trajectories.case_repo_conflict",
                            "case_id": cid,
                            "repos": [prev_repo, repo]
                        }),
                    ));
                }
            } else {
                repo_of_case.insert(cid, repo);
            }
        }
        by_repo.entry(repo).or_default().push(pair.clone());
    }

    let real_repos: Vec<&str> = by_repo
        .keys()
        .copied()
        .filter(|r| !is_fallback_repo_hash(r))
        .collect();
    let total_non_synth_repos = by_repo.len();
    if real_repos.len() < SEALED_TEST_MIN_REPOS || total_non_synth_repos < SEALED_TEST_MIN_REPOS + 3
    {
        return Err(Fault::new(
            Code::Case,
            json!({
                "at": "partition_trajectories",
                "real_repos": real_repos.len(),
                "total_non_synth_repos": total_non_synth_repos,
                "min_sealed_repos": SEALED_TEST_MIN_REPOS,
                "min_total_repos": SEALED_TEST_MIN_REPOS + 3,
                "reason": "insufficient_distinct_real_repos"
            }),
        ));
    }

    let hash_repo = |repo: &str| -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(seed.to_le_bytes());
        hasher.update(repo.as_bytes());
        hasher.finalize().into()
    };

    let mut ranked_real: Vec<([u8; 32], &str)> =
        real_repos.into_iter().map(|r| (hash_repo(r), r)).collect();
    ranked_real.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

    let sealed_count = (total_non_synth_repos / 5)
        .max(SEALED_TEST_MIN_REPOS)
        .min(ranked_real.len())
        .min(total_non_synth_repos - 3);

    let mut out = TrajectoryPartitions::default();
    let mut remaining: Vec<([u8; 32], &str)> = Vec::new();
    for (idx, (key, repo)) in ranked_real.into_iter().enumerate() {
        if idx < sealed_count {
            out.sealed_test
                .extend(by_repo.remove(repo).unwrap_or_default());
        } else {
            remaining.push((key, repo));
        }
    }
    for &repo in by_repo.keys() {
        if is_fallback_repo_hash(repo) {
            remaining.push((hash_repo(repo), repo));
        }
    }
    remaining.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

    let rem = remaining.len();
    let cal_count = (rem / 5).max(1);
    let select_count = (rem / 5).max(1);
    for (idx, (_, repo)) in remaining.into_iter().enumerate() {
        let items = by_repo.remove(repo).unwrap_or_default();
        if idx < select_count {
            out.dev_select.extend(items);
        } else if idx < select_count + cal_count {
            out.dev_cal.extend(items);
        } else {
            out.dev_train.extend(items);
        }
    }
    out.dev_train.extend(synthetic_train);

    validate_disjoint_partitions(&out, true)?;
    Ok(out)
}

/// Hard Rust invariant before `MC-C1`: fails with `Code::Leak` if ANY `source_repo_hash` or
/// `case_id` appears in more than one partition or if `synthetic:*` escapes `dev_train`, and with
/// `Code::Case` if `sealed_test` contains fallback `case:*` hashes or fewer than
/// `SEALED_TEST_MIN_REPOS` distinct real repos when `require_min_sealed` is true (`MC-S0`, `L0-02`, `L0-06`).
pub fn validate_disjoint_partitions(
    partitions: &TrajectoryPartitions,
    require_min_sealed: bool,
) -> Res<()> {
    let buckets: [(&str, &[TrajectoryPair]); 4] = [
        ("dev_train", &partitions.dev_train),
        ("dev_cal", &partitions.dev_cal),
        ("dev_select", &partitions.dev_select),
        ("sealed_test", &partitions.sealed_test),
    ];

    let mut seen_repos: BTreeMap<&str, &str> = BTreeMap::new();
    let mut seen_cases: BTreeMap<&str, &str> = BTreeMap::new();
    let mut sealed_real_repos: BTreeSet<&str> = BTreeSet::new();

    for (name, items) in buckets {
        let mut local_repos: BTreeSet<&str> = BTreeSet::new();
        let mut local_cases: BTreeSet<&str> = BTreeSet::new();
        for pair in items {
            let repo = pair.source_repo_hash.trim();
            if repo.is_empty() {
                return Err(Fault::new(
                    Code::Input,
                    json!({ "at": name, "reason": "empty_source_repo_hash" }),
                ));
            }
            if is_synthetic_pair(pair) && name != "dev_train" {
                return Err(Fault::new(
                    Code::Leak,
                    json!({
                        "at": "trajectory.synthetic_outside_dev_train",
                        "partition": name,
                        "source_repo_hash": repo,
                        "case_id": pair.case_id
                    }),
                ));
            }
            if name == "sealed_test" {
                if is_fallback_repo_hash(repo) {
                    return Err(Fault::new(
                        Code::Case,
                        json!({
                            "at": "trajectory.fallback_repo_in_sealed_test",
                            "source_repo_hash": repo
                        }),
                    ));
                }
                sealed_real_repos.insert(repo);
            }
            local_repos.insert(repo);
            if let Some(cid) = pair
                .case_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                local_cases.insert(cid);
            }
        }
        for repo in local_repos {
            if let Some(&other) = seen_repos.get(repo) {
                return Err(Fault::new(
                    Code::Leak,
                    json!({
                        "at": "trajectory.partition_repo_overlap",
                        "source_repo_hash": repo,
                        "partitions": [other, name]
                    }),
                ));
            }
            seen_repos.insert(repo, name);
        }
        for cid in local_cases {
            if let Some(&other) = seen_cases.get(cid) {
                return Err(Fault::new(
                    Code::Leak,
                    json!({
                        "at": "trajectory.partition_case_overlap",
                        "case_id": cid,
                        "partitions": [other, name]
                    }),
                ));
            }
            seen_cases.insert(cid, name);
        }
    }

    if require_min_sealed && sealed_real_repos.len() < SEALED_TEST_MIN_REPOS {
        return Err(Fault::new(
            Code::Case,
            json!({
                "at": "trajectory.sealed_test_min_repos",
                "have": sealed_real_repos.len(),
                "need": SEALED_TEST_MIN_REPOS
            }),
        ));
    }
    Ok(())
}

/// Formats curated `TrajectoryPair` winners as anonymized SFT records (`Plan 037` L0-03).
pub fn format_sft_records(
    pairs: &[TrajectoryPair],
    cell_by_h: &BTreeMap<String, u8>,
    rejects_by_h: &BTreeMap<String, u32>,
) -> Res<Vec<SftRecord>> {
    let mut out = Vec::new();
    for p in pairs.iter().filter(|p| p.outcome == TrajectoryOutcome::Winner) {
        let rec = SftRecord {
            agent_schema: p.agent_schema.clone(),
            source_repo_hash: p.source_repo_hash.clone(),
            case_id: p.case_id.clone(),
            prompt: format!(
                "schema={} parent={} cell={:?} delta_target>0",
                p.agent_schema,
                p.genome_before,
                cell_by_h.get(&p.genome_before).copied()
            ),
            chosen: format!(
                "{{\"op\":\"{}\",\"genome_after\":\"{}\",\"fitness_delta\":{:.4}}}",
                p.diff_op, p.genome_after, p.fitness_delta
            ),
            cell: cell_by_h.get(&p.genome_after).copied(),
            guard_rejects: rejects_by_h.get(&p.genome_after).copied().unwrap_or(0),
        };
        let line = serde_json::to_string(&rec).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return Err(Fault::new(Code::Leak, json!({ "at": "format_sft_records" })));
        }
        out.push(rec);
    }
    Ok(out)
}

/// Formats curated `(winner, fossil)` pairs sharing a parent or repo as DPO preference records (`Plan 037` L0-03).
pub fn format_dpo_records(
    pairs: &[TrajectoryPair],
    cell_by_h: &BTreeMap<String, u8>,
    rejects_by_h: &BTreeMap<String, u32>,
) -> Res<Vec<DpoRecord>> {
    let winners: Vec<&TrajectoryPair> = pairs
        .iter()
        .filter(|p| p.outcome == TrajectoryOutcome::Winner)
        .collect();
    let fossils: Vec<&TrajectoryPair> = pairs
        .iter()
        .filter(|p| p.outcome == TrajectoryOutcome::Fossil)
        .collect();

    let mut out = Vec::new();
    for w in &winners {
        let matched_fossil = fossils
            .iter()
            .find(|f| f.genome_before == w.genome_before && f.source_repo_hash == w.source_repo_hash)
            .or_else(|| fossils.iter().find(|f| f.source_repo_hash == w.source_repo_hash));
        let Some(f) = matched_fossil else {
            continue;
        };
        let rec = DpoRecord {
            agent_schema: w.agent_schema.clone(),
            source_repo_hash: w.source_repo_hash.clone(),
            case_id: w.case_id.clone(),
            prompt: format!(
                "schema={} parent={} cell={:?}",
                w.agent_schema,
                w.genome_before,
                cell_by_h.get(&w.genome_before).copied()
            ),
            chosen: format!(
                "{{\"op\":\"{}\",\"genome_after\":\"{}\",\"fitness_delta\":{:.4}}}",
                w.diff_op, w.genome_after, w.fitness_delta
            ),
            rejected: format!(
                "{{\"op\":\"{}\",\"genome_after\":\"{}\",\"fitness_delta\":{:.4}}}",
                f.diff_op, f.genome_after, f.fitness_delta
            ),
            cell: cell_by_h.get(&w.genome_after).copied(),
            guard_rejects: rejects_by_h.get(&f.genome_after).copied().unwrap_or(0),
        };
        let line = serde_json::to_string(&rec).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return Err(Fault::new(Code::Leak, json!({ "at": "format_dpo_records" })));
        }
        out.push(rec);
    }
    Ok(out)
}
