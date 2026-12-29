//! `Plan 048` La Cueva: cave seed, distance, shortest path and the 0-token rehearsal.

use darwin_core::cave::{distance, report, seed, simulate, steps, SimSpec};
use darwin_core::genome::Genome;
use darwin_core::mutate::Variant;
use serde_json::{json, Value};

/// The shipped catalog with the Kaggle campaign seats: the genome `darwin auto` starts from.
fn base() -> Value {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../../agents/parlamento/baml_src/catalog.json"
    ))
    .unwrap();
    let cfg: Value = serde_json::from_str(include_str!(
        "../../../agents/parlamento/campaigns/kaggle.json"
    ))
    .unwrap();
    base["chambers"] = cfg["chambers"].clone();
    base
}

/// The catalog rules that matter for seats (mirrors `parse_catalog`): distinct families in the two
/// debating chambers, and a president that does not share a rival's model.
fn viable(z: &Genome) -> bool {
    let s = |l: &str| &z.seats[l];
    s("lower_house").family != s("senate").family
        && s("president").model != s("lower_house").model
        && s("president").model != s("senate").model
}

fn designed() -> (Genome, darwin_core::genome::Niche) {
    Genome::read(&base()).unwrap()
}

#[test]
fn the_cave_is_viable_skill_free_and_as_far_as_viability_allows() {
    let (z, _) = designed();
    let cave = seed(&z, 7, &viable).unwrap();
    assert!(viable(&cave));
    assert!(cave.expr.values().all(|set| set.is_empty()));
    assert_eq!(cave.complexity_cost(), 0);
    let d = distance(&cave, &z);
    // Same multiset of seats, every skill binding removed.
    let mut a: Vec<_> = cave.seats.values().collect();
    let mut b: Vec<_> = z.seats.values().collect();
    a.sort();
    b.sort();
    assert_eq!(a, b);
    assert_eq!(d.expr, z.complexity_cost());
    assert!(d.seats >= 3, "cave seats too close to the design: {d:?}");
    // Deterministic for a seed.
    assert_eq!(seed(&z, 7, &viable).unwrap(), cave);
}

#[test]
fn no_viable_placement_is_e_viable() {
    let (z, _) = designed();
    let err = seed(&z, 0, &|_: &Genome| false).unwrap_err();
    assert_eq!(err.code, darwin_core::Code::Viable);
}

#[test]
fn the_design_is_reachable_from_the_cave_in_few_point_mutations() {
    let (z, niche) = designed();
    let cave = seed(&z, 1, &viable).unwrap();
    let k = steps(&cave, &z, &niche, &viable).expect("design unreachable from the cave");
    let d = distance(&cave, &z);
    // A swap fixes at most two loci and a flip one binding.
    assert!(k >= d.expr + d.seats.div_ceil(2));
    assert!(k <= d.total);
    assert_eq!(steps(&z, &z, &niche, &viable), Some(0));
}

#[test]
fn the_rehearsal_rediscovers_the_design_without_noise_and_reports_its_price() {
    let (z, niche) = designed();
    let cave = seed(&z, 3, &viable).unwrap();
    let spec = SimSpec { seed: 11, generations: 40, n: 2, cases: 13, noise: 0.0 };
    let sim = simulate(&z, &cave, &niche, &viable, spec).unwrap();
    assert!(sim.found_at.is_some(), "{sim:?}");
    assert_eq!(sim.final_distance.total, 0);
    assert_eq!(sim.runs % 13, 0);
    // Same spec, same answer.
    assert_eq!(simulate(&z, &cave, &niche, &viable, spec).unwrap(), sim);
    // Heavy noise can only cost more runs or fail; it never reports a false rediscovery.
    let noisy = simulate(&z, &cave, &niche, &viable, SimSpec { noise: 4.0, ..spec }).unwrap();
    if noisy.found_at.is_some() {
        assert_eq!(noisy.final_distance.total, 0);
    }
    let bad = SimSpec { generations: 0, ..spec };
    assert_eq!(simulate(&z, &cave, &niche, &viable, bad).unwrap_err().code, darwin_core::Code::Input);
}

#[test]
fn the_report_tells_rediscovered_from_closer() {
    let (z, niche) = designed();
    let cave = seed(&z, 5, &viable).unwrap();
    let adam = Variant::genesis(cave.clone());
    let at_start = report(&z, &cave, &adam, &[adam.clone()], &niche, &viable);
    assert!(!at_start.rediscovered && !at_start.closer && !at_start.designed_born);
    assert_eq!(at_start.d_cave, at_start.d_champion);
    let mut found = Variant::genesis(z.clone());
    found.g = 6;
    found.p = vec![adam.h.clone()];
    let done = report(&z, &cave, &found, &[adam, found.clone()], &niche, &viable);
    assert!(done.rediscovered && done.closer && done.designed_born);
    assert_eq!((done.generations, done.steps_from_champion), (6, Some(0)));
    assert_eq!(json!(done)["d_champion"]["total"], json!(0));
}
