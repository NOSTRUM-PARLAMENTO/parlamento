//! Darwin Galápagos Islands in `Mode::Replay` (`Plan 031` G1-ISLAND, G2-MIGRATE, G3-AUTONOMY, E1-DARWIN-EVAL;
//! `Plan 036` W2-02). Zero LLM tokens, zero USD, lazy materialization (`>= 5` fixtures), bounded autonomous
//! replay ticks, and HMAC-SHA256 leak-free migration across islands.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::archive::{describe_behavior, MapElitesArchive};
use crate::fitness::{sanitize_unit, Fitness};
use crate::genome_v2::{AgentGenome, GenomeAdapter, MetaLocus, ParlamentoAdapter};
use crate::guard::{self, CATALOG};
use crate::mutate::Rng;
use crate::store::{Store, DEFAULT_FOSSIL_CAP};
use crate::{Code, Fault, Res};

pub const MIN_ISLAND_FIXTURES: usize = 5;
pub const MAX_STAGNANT_GENERATIONS: usize = 3;
pub const MAX_GENERATIONS_PER_TICK: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IslandFixture {
    pub id: String,
    /// Preferred debate rigor bin (`0..=2`) for this domain fixture.
    pub target_rigor: u8,
    /// Preferred posture bin (`0..=2`) for this domain fixture.
    pub target_posture: u8,
    /// Preferred structural diversity bin (`0..=2`).
    pub target_diversity: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IslandProfile {
    pub project_hash: String,
    pub archetype_bin: u8,
    pub max_workers: usize,
    pub fixtures: Vec<IslandFixture>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TickReport {
    pub generations_run: usize,
    pub stagnant_generations: usize,
    pub filled_cells: usize,
    pub promote_allowed: bool,
}

/// Typed discrete genotype migrant with HMAC-SHA256 `origin_commitment` (`G2-MIGRATE`).
/// Excludes `Fossil.reg`, `spark_tags`, and raw project identifiers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrantPayload {
    pub origin_commitment: String,
    pub genome: AgentGenome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub attempted: usize,
    pub accepted: usize,
    pub rejected_global_invalid: usize,
    pub origin_commitment: String,
}

pub struct Island {
    pub profile: IslandProfile,
    pub root: PathBuf,
    pub store: Store,
    pub archive: MapElitesArchive,
}

impl Island {
    /// Lazy materialization (`G1-ISLAND`): refuses `< 5` deterministic fixtures with `Code::Case`
    /// so empty JSONL island stores are never created.
    pub fn materialize(base_root: &Path, profile: IslandProfile) -> Res<Self> {
        if profile.project_hash.trim().is_empty() {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "island.project_hash" }),
            ));
        }
        if profile.fixtures.len() < MIN_ISLAND_FIXTURES {
            return Err(Fault::new(
                Code::Case,
                json!({
                    "at": "island.materialize",
                    "fixtures": profile.fixtures.len(),
                    "min_fixtures": MIN_ISLAND_FIXTURES
                }),
            ));
        }
        let root = base_root.join("islands").join(&profile.project_hash);
        let store = Store::open(&root, DEFAULT_FOSSIL_CAP)?;
        let archive = store.load_archive()?;
        Ok(Self {
            profile,
            root,
            store,
            archive,
        })
    }

    /// Deterministic context-cost proxy + graduated domain coverage `cov` in `[0.0, 1.0]` (`G1-ISLAND`).
    pub fn evaluate_replay_fitness(&self, genome: &AgentGenome, base: &Value) -> Fitness {
        let adapter = ParlamentoAdapter;
        let expressed = adapter.express(genome, base);
        let breaches = match &expressed {
            Ok(phen) => guard::check_adapter(&adapter, &[CATALOG.to_string()], base, phen),
            Err(_) => vec![guard::Breach {
                e: Code::Genome,
                at: "express".into(),
            }],
        };
        let el = breaches.is_empty() && genome.is_valid() && adapter.validate(genome, base);

        // Deterministic context-cost proxy: rounds + active skills -> efficiency in [0, 1].
        let rounds = genome
            .colosseum
            .as_ref()
            .map(|c| c.rounds as f64)
            .unwrap_or(1.0);
        let active_skills: f64 = genome.expr.values().map(|s| s.len() as f64).sum();
        let est_cost = (rounds * 2.0 + active_skills).clamp(1.0, 10.0);
        let ef = sanitize_unit(1.0 - (est_cost - 1.0) / 9.0);

        let probe_fit = Fitness {
            h: genome.hash(),
            el,
            has_behavioral: false,
            a: 0.0,
            cov: 0.0,
            w: 0.0,
            ef,
            amp: 1.0,
            tok: 0.0,
            n: self.profile.fixtures.len(),
        };
        let coord = describe_behavior(genome, &probe_fit);
        let cov = domain_coverage(coord.0, &self.profile.fixtures);

        Fitness {
            cov: if el { cov } else { 0.0 },
            ..probe_fit
        }
    }

    /// Bounded autonomous mutation strictly in `Mode::Replay` at 0 tokens (`G3-AUTONOMY`).
    /// Stops deterministically after `MAX_STAGNANT_GENERATIONS` (3) stagnant generations or
    /// `max_gens.min(MAX_GENERATIONS_PER_TICK)` (<= 8). Never allows promotion (`promote_allowed = false`).
    pub fn run_autonomous_replay_tick(
        &mut self,
        base: &Value,
        seed: u64,
        max_gens: usize,
    ) -> Res<TickReport> {
        let adapter = ParlamentoAdapter;
        let (seed_genome, niche) = adapter.read(base)?;
        let seed_fit = self.evaluate_replay_fitness(&seed_genome, base);
        self.archive.insert_replay(seed_genome.clone(), seed_fit);

        let mut rng = Rng::new(seed);
        let meta = MetaLocus::default().clamped();
        let limit = max_gens.clamp(1, MAX_GENERATIONS_PER_TICK);
        let mut stagnant = 0usize;
        let mut gens = 0usize;

        for _ in 0..limit {
            gens += 1;
            let mut improved = false;
            for _ in 0..16 {
                let parent = self
                    .archive
                    .pick_parent(&meta, &mut rng)
                    .map(|e| e.z.clone())
                    .unwrap_or_else(|| seed_genome.clone());
                let candidate = if rng.below(100) < 30 && self.archive.replay.len() >= 2 {
                    self.archive
                        .pick_parent(&meta, &mut rng)
                        .and_then(|mate| parent.cross_v2(&mate.z, &mut rng))
                        .or_else(|| parent.mutate_v2(&niche, &mut rng))
                } else {
                    parent.mutate_v2(&niche, &mut rng)
                };
                if let Some(child) = candidate {
                    if !child.is_valid() || !adapter.validate(&child, base) {
                        continue;
                    }
                    let fit = self.evaluate_replay_fitness(&child, base);
                    if fit.el && self.archive.insert_replay_with_parent(child, fit, Some(parent.hash())) {
                        improved = true;
                    }
                }
            }
            if improved {
                stagnant = 0;
            } else {
                stagnant += 1;
                if stagnant >= MAX_STAGNANT_GENERATIONS {
                    break;
                }
            }
        }

        self.store.save_archive(&self.archive)?;
        Ok(TickReport {
            generations_run: gens,
            stagnant_generations: stagnant,
            filled_cells: self.archive.replay.len(),
            promote_allowed: false,
        })
    }
}

fn domain_coverage(coord: [u8; 4], fixtures: &[IslandFixture]) -> f64 {
    if fixtures.is_empty() {
        return 0.0;
    }
    let sum: f64 = fixtures
        .iter()
        .map(|f| {
            let dist = coord[0].abs_diff(f.target_rigor.min(2)) as f64
                + coord[2].abs_diff(f.target_posture.min(2)) as f64
                + coord[3].abs_diff(f.target_diversity.min(2)) as f64;
            (1.0 - dist / 6.0).clamp(0.0, 1.0)
        })
        .sum();
    sanitize_unit(sum / fixtures.len() as f64)
}

/// RFC 2104 HMAC-SHA256 over `sha2` (0 new crates) for leak-free `origin_commitment` (`G2-MIGRATE`).
pub fn hmac_sha256_hex(key: &[u8], msg: &str) -> String {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        k[..32].copy_from_slice(&digest);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg.as_bytes());
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    crate::hex_encode(&outer.finalize())
}

/// Reads global guard-invalidated hashes (`global_invalid.jsonl`) shared across islands (`G2-MIGRATE`).
pub fn load_global_invalid(base_root: &Path) -> BTreeSet<String> {
    let path = base_root.join("global_invalid.jsonl");
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeSet::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .collect()
}

/// Migrates `k` (`1..=3`) Pareto-frontier elites from `from` to `to` in `Mode::Replay` at 0 tokens (`G2-MIGRATE`).
pub fn migrate_between_islands(
    base_root: &Path,
    from: &Island,
    to: &mut Island,
    k: usize,
    hmac_key: &[u8],
    base: &Value,
) -> Res<(MigrationReport, Vec<MigrantPayload>)> {
    if !(1..=3).contains(&k) {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "migrate.k", "k": k, "range": "1..=3" }),
        ));
    }
    let global_invalid = load_global_invalid(base_root);
    let commitment = hmac_sha256_hex(hmac_key, &from.profile.project_hash);
    let frontier = from.archive.pareto_frontier(k.max(3));

    let mut payloads = Vec::new();
    let mut attempted = 0usize;
    let mut accepted = 0usize;
    let mut rejected_global_invalid = 0usize;

    for elite in frontier.into_iter().take(k) {
        attempted += 1;
        if global_invalid.contains(&elite.h) {
            rejected_global_invalid += 1;
            continue;
        }
        let payload = MigrantPayload {
            origin_commitment: commitment.clone(),
            genome: elite.z.clone(),
        };
        let serialized = serde_json::to_string(&payload)
            .map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if serialized.contains(&from.profile.project_hash) {
            return Err(Fault::new(
                Code::Leak,
                json!({ "at": "migrate.origin_leak" }),
            ));
        }
        let fit = to.evaluate_replay_fitness(&payload.genome, base);
        let coord = describe_behavior(&payload.genome, &fit);
        let cell = coord.cell_id();
        let passes_gate = fit.el
            && to
                .archive
                .replay
                .get(&cell)
                .is_none_or(|existing| fit.cov >= existing.f.cov);
        if passes_gate && to.archive.insert_replay(payload.genome.clone(), fit) {
            accepted += 1;
        }
        payloads.push(payload);
    }

    to.store.save_archive(&to.archive)?;
    Ok((
        MigrationReport {
            attempted,
            accepted,
            rejected_global_invalid,
            origin_commitment: commitment,
        },
        payloads,
    ))
}

/// Jaccard overlap between two sets of frontier cell IDs (`E1-DARWIN-EVAL`).
pub fn frontier_jaccard(a: &[usize], b: &[usize]) -> f64 {
    let sa: BTreeSet<usize> = a.iter().copied().collect();
    let sb: BTreeSet<usize> = b.iter().copied().collect();
    let union = sa.union(&sb).count();
    if union == 0 {
        return 0.0;
    }
    sa.intersection(&sb).count() as f64 / union as f64
}
