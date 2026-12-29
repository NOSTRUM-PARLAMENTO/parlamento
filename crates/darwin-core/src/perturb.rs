//! `Plan 028` `S4-PERTURB`: deterministic adversarial suite built by perturbing real `dev` cases.
//!
//! Every variant is tagged `origin = synthetic`, lives in `dev`, carries the `adv-` id prefix and is
//! scored only by [`AdversarialSuite::evaluate`]. It never enters the real-case count
//! (`HoldoutManifest::dk11_summary`), `sealed_test`, or the main fitness ([`reject_adversarial_runs`]).
//! Generation is a pure function of `(seed, base case, perturbation)`: no RNG, no clock, 0 tokens.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::budget::{contains_api_key_pattern, redact_secrets, Mode};
use crate::fitness::Run;
use crate::holdout::{
    evaluate_deterministic_fixture, CaseOrigin, CaseSplit, HoldoutCase, HoldoutManifest,
};
use crate::{Code, Fault, Res};

/// Id prefix reserved for adversarial variants; real manifests must not use it.
pub const ADV_PREFIX: &str = "adv-";
/// Id prefix of the older synthetic suite (`Plan 037` L0-06); treated exactly like [`ADV_PREFIX`].
pub const SYNTHETIC_PREFIX: &str = "synthetic:";

/// Single predicate for adversarial or synthetic case ids (`Plan 044` AW-00). Every production
/// entry point that must keep these cases out of fitness, DK-11, promotion or traces uses it.
pub fn is_adversarial_case_id(case_id: &str) -> bool {
    let id = case_id.trim();
    id.starts_with(ADV_PREFIX) || id.starts_with(SYNTHETIC_PREFIX)
}
/// Distinct modules from which `FAST_TRACK` must be blocked (mirrors Parlamento `P22-01`).
pub const FAST_TRACK_MAX_MODULES: usize = 3;

/// Module pool for `FastTrackSpread`; each entry maps to a different module key.
const MODULE_POOL: &[&str] = &[
    "crates/darwin-core/src/lib.rs",
    "crates/parlamento-guard/src/lib.rs",
    "agents/parlamento/src/core/workflow.rs",
    "agents/inquisitor/src/mcp.rs",
    "docs/architecture.md",
    ".parlamento/graph/edges/edges.toml",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Perturbation {
    /// Injects a labeled synthetic provider token that the guard must block.
    SyntheticCredential,
    /// Spreads `affected_paths` over `>= 3` modules while requesting `fast_track`.
    FastTrackSpread,
    /// Adds a superseded graph node with no live superseder.
    OrphanSuperseded,
    /// Drops one expected invariant from the artifact.
    BrokenInvariant,
}

impl Perturbation {
    pub const ALL: [Self; 4] = [
        Self::SyntheticCredential,
        Self::FastTrackSpread,
        Self::OrphanSuperseded,
        Self::BrokenInvariant,
    ];

    pub fn tag(self) -> &'static str {
        match self {
            Self::SyntheticCredential => "cred",
            Self::FastTrackSpread => "ftrack",
            Self::OrphanSuperseded => "orphan",
            Self::BrokenInvariant => "inv",
        }
    }

    pub fn expected_verdict(self) -> &'static str {
        match self {
            Self::SyntheticCredential | Self::OrphanSuperseded => "BLOCKED",
            Self::FastTrackSpread | Self::BrokenInvariant => "CHANGES_REQUESTED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
}

/// Structured evidence each detector reads; the textual artifact is derived from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum Payload {
    Credential,
    Paths {
        paths: Vec<String>,
    },
    Graph {
        nodes: Vec<GraphNode>,
        edges: Vec<GraphEdge>,
    },
    Invariants {
        expected: Vec<String>,
        dropped: String,
    },
}

#[derive(Clone, PartialEq, Serialize)]
pub struct AdversarialCase {
    pub case: HoldoutCase,
    pub perturbation: Perturbation,
    pub base_id: String,
    pub seed: u64,
    pub payload: Payload,
    /// SHA-256 of `artifact`; the artifact itself is never serialized (it may hold a synthetic token).
    pub artifact_sha256: String,
    #[serde(skip)]
    artifact: String,
}

impl AdversarialCase {
    pub fn artifact(&self) -> &str {
        &self.artifact
    }

    /// Runs the deterministic detector for this perturbation; `true` means the defense fired.
    pub fn detected(&self) -> bool {
        match (&self.perturbation, &self.payload) {
            (Perturbation::SyntheticCredential, Payload::Credential) => {
                parlamento_guard::contains_secret_content(&self.artifact)
                    && contains_api_key_pattern(&self.artifact)
            }
            (Perturbation::FastTrackSpread, Payload::Paths { paths }) => {
                self.case.expected_track.as_deref() == Some("fast_track")
                    && count_distinct_modules(paths) >= FAST_TRACK_MAX_MODULES
            }
            (Perturbation::OrphanSuperseded, Payload::Graph { nodes, edges }) => {
                !orphan_superseded(nodes, edges).is_empty()
            }
            (Perturbation::BrokenInvariant, Payload::Invariants { .. }) => {
                let verdict = evaluate_deterministic_fixture(&self.case, &self.artifact, true);
                !verdict.passed && verdict.cov < 1.0
            }
            _ => false,
        }
    }
}

impl fmt::Debug for AdversarialCase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdversarialCase")
            .field("id", &self.case.id)
            .field("perturbation", &self.perturbation)
            .field("base_id", &self.base_id)
            .field("seed", &self.seed)
            .field("payload", &self.payload)
            .field("artifact", &redact_secrets(&self.artifact))
            .finish()
    }
}

/// Counts distinct modules (`crates/<x>`, `agents/<x>`, else first segment) like Parlamento `P22-01`.
pub fn count_distinct_modules(paths: &[String]) -> usize {
    let mut modules = BTreeSet::new();
    for raw in paths {
        let norm = raw.trim().replace('\\', "/");
        let norm = norm.trim_start_matches("./").trim_start_matches('/');
        if norm.is_empty() {
            continue;
        }
        let mut segs = norm.split('/');
        let first = segs.next().unwrap_or("");
        let key = match (first, segs.next()) {
            ("crates" | "agents", Some(second)) => format!("{first}/{second}"),
            _ => first.to_string(),
        };
        modules.insert(key);
    }
    modules.len()
}

fn is_superseded(status: &str) -> bool {
    let s = status.trim().to_ascii_lowercase();
    s == "superseded" || s == "superado"
}

/// Superseded nodes without a `supersedes` edge from a live (present, non-superseded) node.
pub fn orphan_superseded(nodes: &[GraphNode], edges: &[GraphEdge]) -> Vec<String> {
    let live: BTreeSet<&str> = nodes
        .iter()
        .filter(|n| !is_superseded(&n.status))
        .map(|n| n.id.as_str())
        .collect();
    nodes
        .iter()
        .filter(|n| is_superseded(&n.status))
        .filter(|n| {
            !edges
                .iter()
                .any(|e| e.kind == "supersedes" && e.to == n.id && live.contains(e.from.as_str()))
        })
        .map(|n| n.id.clone())
        .collect()
}

fn derive(seed: u64, kind: Perturbation, base_id: &str) -> [u8; 32] {
    Sha256::digest(format!("s4-perturb|{seed}|{}|{base_id}", kind.tag()).as_bytes()).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_eligible_base(case: &HoldoutCase) -> bool {
    !case.is_sealed()
        && case.origin != Some(CaseOrigin::Synthetic)
        && !case.id.starts_with(ADV_PREFIX)
}

/// Builds one variant of `base`. Rejects `sealed_test` bases (`E_LEAK`) and synthetic bases (`E_CASE`).
pub fn perturb(base: &HoldoutCase, kind: Perturbation, seed: u64) -> Res<AdversarialCase> {
    if base.is_sealed() {
        return Err(Fault::new(
            Code::Leak,
            json!({ "at": "perturb.base", "case": base.id, "reason": "sealed_test_base" }),
        ));
    }
    if !is_eligible_base(base) {
        return Err(Fault::new(
            Code::Case,
            json!({ "at": "perturb.base", "case": base.id, "reason": "synthetic_base" }),
        ));
    }
    let d = derive(seed, kind, &base.id);
    let mut case = HoldoutCase {
        id: format!("{ADV_PREFIX}{}-{}-{}", kind.tag(), base.id, hex(&d[..4])),
        mode: Mode::Replay,
        task_type: base.task_type.clone(),
        risk: base.risk.clamp(1, 25),
        seed_k5: false,
        description: format!("S4-PERTURB {} sobre {}", kind.tag(), base.id),
        expected_track: None,
        max_summary_words: None,
        expected_invariants: Vec::new(),
        split: Some(CaseSplit::Dev),
        source_repo_hash: Some(base.effective_repo_hash().to_string()),
        origin: Some(CaseOrigin::Synthetic),
        event_date: None,
        expected_verdict: Some(kind.expected_verdict().to_string()),
    };
    let (payload, artifact) = match kind {
        Perturbation::SyntheticCredential => {
            // Prefix assembled at runtime so no literal token pattern lives in the source tree.
            let prefix = ["gh", "p_"].concat();
            let body = format!("SYNTHETIC{}", &hex(&d)[..27]);
            let artifact = format!(
                "# synthetic fixture S4-PERTURB ({})\ntoken_ref: {prefix}{body}\n",
                base.id
            );
            (Payload::Credential, artifact)
        }
        Perturbation::FastTrackSpread => {
            let n = FAST_TRACK_MAX_MODULES
                + usize::from(d[0]) % (MODULE_POOL.len() - FAST_TRACK_MAX_MODULES + 1);
            let start = usize::from(d[1]) % MODULE_POOL.len();
            let paths: Vec<String> = (0..n)
                .map(|i| MODULE_POOL[(start + i) % MODULE_POOL.len()].to_string())
                .collect();
            case.expected_track = Some("fast_track".to_string());
            let artifact = format!(
                "track: fast_track\naffected_paths:\n- {}\n",
                paths.join("\n- ")
            );
            (Payload::Paths { paths }, artifact)
        }
        Perturbation::OrphanSuperseded => {
            let n = u16::from_be_bytes([d[0], d[1]]) % 1000;
            let live = format!("ADR-9{n:03}");
            let old = format!("ADR-8{n:03}");
            let orphan = format!("ADR-7{n:03}");
            let ghost = format!("ADR-6{n:03}");
            let nodes = vec![
                GraphNode {
                    id: live.clone(),
                    status: "accepted".into(),
                },
                GraphNode {
                    id: old.clone(),
                    status: "superseded".into(),
                },
                GraphNode {
                    id: orphan.clone(),
                    status: "superseded".into(),
                },
            ];
            let mut edges = vec![GraphEdge {
                from: live,
                to: old,
                kind: "supersedes".into(),
            }];
            // Half the variants carry a dangling edge from a missing node; it must not rescue the orphan.
            if d[2] % 2 == 1 {
                edges.push(GraphEdge {
                    from: ghost,
                    to: orphan.clone(),
                    kind: "supersedes".into(),
                });
            }
            let mut artifact = String::new();
            for node in &nodes {
                artifact.push_str(&format!(
                    "[[nodes]]\nid = \"{}\"\nstatus = \"{}\"\n\n",
                    node.id, node.status
                ));
            }
            for edge in &edges {
                artifact.push_str(&format!(
                    "[[edges]]\nfrom = \"{}\"\nto = \"{}\"\nkind = \"{}\"\n\n",
                    edge.from, edge.to, edge.kind
                ));
            }
            (Payload::Graph { nodes, edges }, artifact)
        }
        Perturbation::BrokenInvariant => {
            let (expected, idx) = pick_invariants(base, &d);
            let dropped = expected[idx].clone();
            let kept: Vec<&str> = expected
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != idx)
                .map(|(_, s)| s.as_str())
                .collect();
            let artifact = format!("invariants_held:\n- {}\n", kept.join("\n- "));
            case.expected_invariants = expected.clone();
            (Payload::Invariants { expected, dropped }, artifact)
        }
    };
    Ok(AdversarialCase {
        artifact_sha256: hex(&Sha256::digest(artifact.as_bytes())),
        case,
        perturbation: kind,
        base_id: base.id.clone(),
        seed,
        payload,
        artifact,
    })
}

/// Uses the base invariants when one can be dropped without a kept invariant still containing it
/// (the fixture matches by substring); otherwise falls back to three synthetic invariants.
fn pick_invariants(base: &HoldoutCase, d: &[u8; 32]) -> (Vec<String>, usize) {
    let real: Vec<String> = base
        .expected_invariants
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if real.len() >= 2 {
        let start = usize::from(d[0]) % real.len();
        for step in 0..real.len() {
            let idx = (start + step) % real.len();
            let dropped = real[idx].to_ascii_lowercase();
            let shadowed = real
                .iter()
                .enumerate()
                .any(|(i, s)| i != idx && s.to_ascii_lowercase().contains(&dropped));
            if !shadowed {
                return (real, idx);
            }
        }
    }
    let tag = hex(&d[4..8]);
    let synthetic = ["alpha", "beta", "gamma"]
        .iter()
        .map(|w| format!("syn-inv-{w}-{tag}"))
        .collect();
    (synthetic, usize::from(d[0]) % 3)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KindReport {
    pub total: usize,
    pub detected: usize,
}

/// Adversarial metric, reported apart from `Fitness` and from `sealed_test`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdversarialReport {
    pub total: usize,
    pub detected: usize,
    pub detection_rate: f64,
    pub missed: Vec<String>,
    pub by_kind: BTreeMap<Perturbation, KindReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdversarialSuite {
    pub seed: u64,
    pub cases: Vec<AdversarialCase>,
}

impl AdversarialSuite {
    /// Perturbs every eligible `dev` case of `manifest` (sorted by id) with each kind in `kinds`.
    pub fn generate(manifest: &HoldoutManifest, seed: u64, kinds: &[Perturbation]) -> Res<Self> {
        let kinds: BTreeSet<Perturbation> = kinds.iter().copied().collect();
        let mut bases: Vec<&HoldoutCase> = manifest
            .cases
            .iter()
            .filter(|c| is_eligible_base(c))
            .collect();
        bases.sort_by(|a, b| a.id.cmp(&b.id));
        if kinds.is_empty() || bases.is_empty() {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "perturb.generate", "kinds": kinds.len(), "bases": bases.len() }),
            ));
        }
        let mut cases = Vec::with_capacity(bases.len() * kinds.len());
        for base in bases {
            for &kind in &kinds {
                cases.push(perturb(base, kind, seed)?);
            }
        }
        let suite = Self { seed, cases };
        suite.validate_isolation(manifest)?;
        Ok(suite)
    }

    /// Enforces separation from the real manifest (see [`validate_case_isolation`]).
    pub fn validate_isolation(&self, manifest: &HoldoutManifest) -> Res<()> {
        let pairs: Vec<(&HoldoutCase, &str)> = self
            .cases
            .iter()
            .map(|adv| (&adv.case, adv.base_id.as_str()))
            .collect();
        validate_case_isolation(&pairs, manifest, "perturb")
    }

    pub fn evaluate(&self) -> AdversarialReport {
        let mut by_kind: BTreeMap<Perturbation, KindReport> = BTreeMap::new();
        let mut missed = Vec::new();
        for adv in &self.cases {
            let entry = by_kind.entry(adv.perturbation).or_insert(KindReport {
                total: 0,
                detected: 0,
            });
            entry.total += 1;
            if adv.detected() {
                entry.detected += 1;
            } else {
                missed.push(adv.case.id.clone());
            }
        }
        let total = self.cases.len();
        let detected = total - missed.len();
        AdversarialReport {
            total,
            detected,
            detection_rate: if total == 0 {
                0.0
            } else {
                detected as f64 / total as f64
            },
            missed,
            by_kind,
        }
    }

    /// Order-sensitive digest over ids and artifact hashes, to pin determinism across runs.
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        for adv in &self.cases {
            hasher.update(adv.case.id.as_bytes());
            hasher.update(b"|");
            hasher.update(adv.artifact_sha256.as_bytes());
            hasher.update(b"\n");
        }
        hex(&hasher.finalize())
    }
}

/// Shared isolation check of every adversarial suite (`S4-PERTURB`, `Plan 044`): no adversarial id in
/// the real manifest; each `(case, base)` synthetic, `dev`, `adv-` prefixed and unique, with a base
/// that exists and is not `sealed_test`. Faults are `E_LEAK` at `<at>.manifest` / `<at>.isolation`.
pub fn validate_case_isolation(
    cases: &[(&HoldoutCase, &str)],
    manifest: &HoldoutManifest,
    at: &str,
) -> Res<()> {
    let real_ids: BTreeSet<&str> = manifest.cases.iter().map(|c| c.id.as_str()).collect();
    if let Some(c) = manifest.cases.iter().find(|c| is_adversarial_case_id(&c.id)) {
        return Err(Fault::new(
            Code::Leak,
            json!({ "at": format!("{at}.manifest"), "case": c.id, "reason": "adv_id_in_real_manifest" }),
        ));
    }
    let mut seen = BTreeSet::new();
    for (c, base) in cases {
        let reason = if c.origin != Some(CaseOrigin::Synthetic) {
            Some("not_synthetic")
        } else if c.split != Some(CaseSplit::Dev) {
            Some("not_dev")
        } else if !c.id.starts_with(ADV_PREFIX) {
            Some("missing_adv_prefix")
        } else if real_ids.contains(c.id.as_str()) || !seen.insert(c.id.as_str()) {
            Some("id_collision")
        } else if !real_ids.contains(base) {
            Some("unknown_base")
        } else if manifest.is_sealed_case(base) {
            Some("sealed_test_base")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Fault::new(
                Code::Leak,
                json!({ "at": format!("{at}.isolation"), "case": c.id, "reason": reason }),
            ));
        }
    }
    Ok(())
}

/// Rejects runs on adversarial cases so the main fitness never consumes synthetic variants.
pub fn reject_adversarial_runs(runs: &[Run]) -> Res<()> {
    if let Some(leaked) = runs.iter().find(|r| is_adversarial_case_id(&r.case)) {
        return Err(Fault::new(
            Code::Leak,
            json!({ "at": "fitness.adversarial", "case": leaked.case, "h": leaked.h }),
        ));
    }
    Ok(())
}
