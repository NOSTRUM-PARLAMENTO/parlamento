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
use crate::store::Fossil;
use crate::surrogate::scalar_fitness;
use crate::{Code, Fault, Res};

/// Minimum distinct repositories required in `sealed_test` before starting `MC-C1` (`Plan 035` MC-S0).
pub const SEALED_TEST_MIN_REPOS: usize = 10;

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
    let mut hex = String::with_capacity(21);
    hex.push_str("case:");
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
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
/// `source_repo_hash` with at least `SEALED_TEST_MIN_REPOS` (10) distinct repos in `sealed_test` (`MC-S0`).
pub fn partition_trajectories(pairs: &[TrajectoryPair], seed: u64) -> Res<TrajectoryPartitions> {
    let mut by_repo: BTreeMap<&str, Vec<TrajectoryPair>> = BTreeMap::new();
    let mut repo_of_case: BTreeMap<&str, &str> = BTreeMap::new();

    for pair in pairs {
        let repo = pair.source_repo_hash.trim();
        if repo.is_empty() {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "partition_trajectories", "reason": "empty_source_repo_hash" }),
            ));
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

    let total_repos = by_repo.len();
    if total_repos < SEALED_TEST_MIN_REPOS + 3 {
        return Err(Fault::new(
            Code::Case,
            json!({
                "at": "partition_trajectories",
                "repos": total_repos,
                "min_sealed_repos": SEALED_TEST_MIN_REPOS,
                "min_total_repos": SEALED_TEST_MIN_REPOS + 3,
                "reason": "insufficient_distinct_repos"
            }),
        ));
    }

    let mut ranked_repos: Vec<([u8; 32], &str)> = by_repo
        .keys()
        .map(|&repo| {
            let mut hasher = Sha256::new();
            hasher.update(seed.to_le_bytes());
            hasher.update(repo.as_bytes());
            let key: [u8; 32] = hasher.finalize().into();
            (key, repo)
        })
        .collect();
    ranked_repos.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

    let sealed_count = (total_repos / 5)
        .max(SEALED_TEST_MIN_REPOS)
        .min(total_repos - 3);
    let rem = total_repos - sealed_count;
    let cal_count = (rem / 5).max(1);
    let select_count = (rem / 5).max(1);
    let train_count = rem - cal_count - select_count;

    let mut out = TrajectoryPartitions::default();
    for (idx, (_, repo)) in ranked_repos.into_iter().enumerate() {
        let items = by_repo.remove(repo).unwrap_or_default();
        if idx < sealed_count {
            out.sealed_test.extend(items);
        } else if idx < sealed_count + select_count {
            out.dev_select.extend(items);
        } else if idx < sealed_count + select_count + cal_count {
            out.dev_cal.extend(items);
        } else {
            let _ = train_count;
            out.dev_train.extend(items);
        }
    }

    validate_disjoint_partitions(&out, true)?;
    Ok(out)
}

/// Hard Rust invariant before `MC-C1`: fails with `Code::Leak` if ANY `source_repo_hash` or
/// `case_id` appears in more than one partition, and with `Code::Case` if `sealed_test` has
/// fewer than `SEALED_TEST_MIN_REPOS` distinct repos when `require_min_sealed` is true (`MC-S0`).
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
    let mut sealed_repos: BTreeSet<&str> = BTreeSet::new();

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
            local_repos.insert(repo);
            if name == "sealed_test" {
                sealed_repos.insert(repo);
            }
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

    if require_min_sealed && sealed_repos.len() < SEALED_TEST_MIN_REPOS {
        return Err(Fault::new(
            Code::Case,
            json!({
                "at": "trajectory.sealed_test_min_repos",
                "have": sealed_repos.len(),
                "need": SEALED_TEST_MIN_REPOS
            }),
        ));
    }
    Ok(())
}
