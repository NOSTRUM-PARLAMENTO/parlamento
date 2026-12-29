//! `Plan 050` El Trinquete: distilled mechanism effects, pooled culture and the no-regression rule.

use std::collections::{BTreeMap, BTreeSet};

use darwin_core::budget::Mode;
use darwin_core::fitness::Run;
use darwin_core::genome::{Genome, Seat};
use darwin_core::mutate::{Op, Variant};
use darwin_core::ratchet::{distill, label, mechanism, Culture, SHRINK};
use darwin_core::Code;

fn run(h: &str, case: &str, ok: bool) -> Run {
    serde_json::from_value(serde_json::json!({
        "h": h, "m": Mode::Behavioral, "case": case, "hn": "kaggle", "pf": "min", "tok": 1, "ok": ok
    }))
    .unwrap()
}

fn seat(m: &str) -> Seat {
    Seat { harness: "kaggle".into(), model: m.into(), family: m.into() }
}

fn genome(colosseum: &[&str], swapped: bool) -> Genome {
    let (a, b) = if swapped { ("B", "A") } else { ("A", "B") };
    Genome {
        seats: BTreeMap::from([
            ("lower_house".into(), seat(a)),
            ("senate".into(), seat(b)),
            ("budget".into(), seat("C")),
            ("president".into(), seat("D")),
        ]),
        expr: BTreeMap::from([(
            "logic-colosseum".into(),
            colosseum.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(),
        )]),
    }
}

fn child(h: &str, parent: &str, op: Op, z: Genome) -> Variant {
    Variant { h: h.into(), p: vec![parent.into()], g: 1, o: vec![op], z }
}

fn island() -> (Vec<Variant>, Vec<Run>) {
    let adam = Variant { h: "p".into(), ..Variant::genesis(genome(&[], false)) };
    let on = child("c1", "p", Op::Flip { s: "logic-colosseum".into(), c: "senate".into() }, genome(&["senate"], false));
    let sw = child("c2", "p", Op::Swap { a: "senate".into(), b: "lower_house".into() }, genome(&[], true));
    let mut runs = Vec::new();
    for case in ["beh-dev-01-a", "beh-dev-02-b"] {
        runs.push(run("p", case, false));
        runs.push(run("c1", case, true));
        runs.push(run("c2", case, case.ends_with('a')));
    }
    // A sealed case never counts.
    runs.push(run("c2", "beh-dev-99-sealed", false));
    runs.push(run("p", "beh-dev-99-sealed", true));
    (vec![adam, on, sw], runs)
}

#[test]
fn mechanisms_name_direction_and_sorted_loci_never_hashes() {
    let (v, _) = island();
    assert_eq!(mechanism(&v[0]), None);
    assert_eq!(mechanism(&v[1]).unwrap(), "flip+:logic-colosseum@senate");
    assert_eq!(mechanism(&v[2]).unwrap(), "swap:lower_house|senate");
    let off = child("c3", "c1", Op::Flip { s: "logic-colosseum".into(), c: "senate".into() }, genome(&[], false));
    assert_eq!(mechanism(&off).unwrap(), "flip-:logic-colosseum@senate");
}

#[test]
fn distill_measures_paired_dev_deltas_and_refuses_adversarial_runs() {
    let (v, runs) = island();
    let sealed = BTreeSet::from(["beh-dev-99-sealed".to_string()]);
    let l = distill(&v, &runs, &sealed).unwrap();
    assert_eq!(l.obs, 2);
    let flip = &l.effects["flip+:logic-colosseum@senate"];
    assert_eq!((flip.n, flip.wins, flip.losses), (1, 1, 0));
    assert!((flip.sum - 1.0).abs() < 1e-12);
    let swap = &l.effects["swap:lower_house|senate"];
    assert!((swap.sum - 0.5).abs() < 1e-12);
    assert!((flip.shrunk() - 1.0 / (1.0 + SHRINK)).abs() < 1e-12);
    let mut leaky = runs.clone();
    leaky.push(run("c1", "adv-inj-21-env-comment", true));
    assert_eq!(distill(&v, &leaky, &sealed).unwrap_err().code, Code::Leak);
}

#[test]
fn the_ratchet_never_lets_evidence_shrink_and_pools_across_islands() {
    let (v, runs) = island();
    let l = distill(&v, &runs, &BTreeSet::new()).unwrap();
    let mut culture = Culture::default();
    assert!(culture.absorb("kaggle", l.clone()).unwrap());
    assert!(!culture.absorb("kaggle", l.clone()).unwrap());
    let poorer = distill(&v[..2], &runs, &BTreeSet::new()).unwrap();
    assert!(poorer.obs < l.obs);
    assert!(!culture.absorb("kaggle", poorer.clone()).unwrap());
    assert_eq!(culture.islands["kaggle"], l);
    assert!(culture.absorb("vllm", poorer).unwrap());
    let pooled = culture.pooled(None);
    assert_eq!(pooled["flip+:logic-colosseum@senate"].n, 2);
    assert_eq!(culture.pooled(Some("vllm"))["flip+:logic-colosseum@senate"].n, 1);
    assert!(Culture::prior(&pooled, &v[1]) > Culture::prior(&pooled, &v[2]));
    assert_eq!(Culture::prior(&pooled, &v[0]), 0.0);
    // Labels are short and plain; anything else is refused.
    assert_eq!(label("Kaggle-cave").unwrap(), "kaggle-cave");
    for bad in ["", "../x", concat!("/ho", "me/u/islands/k"), &"a".repeat(33)] {
        assert_eq!(culture.absorb(bad, l.clone()).unwrap_err().code, Code::Input);
    }
    // Round trip on disk.
    let dir = std::env::temp_dir().join(format!("darwin-ratchet-{}", std::process::id()));
    let path = dir.join("culture.json");
    culture.save(&path).unwrap();
    assert_eq!(Culture::load(&path).unwrap(), culture);
    assert_eq!(Culture::load(&dir.join("missing.json")).unwrap(), Culture::default());
    let _ = std::fs::remove_dir_all(&dir);
}
