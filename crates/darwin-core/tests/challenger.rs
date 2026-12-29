//! `Plan 049` El Retador: learnability rows and metamorphic proposals, at 0 tokens.
#![cfg(feature = "core-fixtures")]

use darwin_core::advworld::{AdvRun, AdvSuite};
use darwin_core::challenger::{challenge, extended, rows, Standing, Transform, DISTRACTORS, MAX_PROPOSALS};
use darwin_core::holdout::HoldoutManifest;
use darwin_core::perturb::is_adversarial_case_id;
use darwin_core::Code;

const SUITE: &str = include_str!("../../../agents/parlamento/campaigns/adv_cases.json");

fn manifest() -> HoldoutManifest {
    HoldoutManifest::parse(include_str!("../../../.parlamento/holdout/manifest.toml")).unwrap()
}

fn suite() -> AdvSuite {
    AdvSuite::parse(SUITE).unwrap()
}

fn run(s: &AdvSuite, h: &str, case: &str, rep: u32, ok: bool) -> AdvRun {
    AdvRun {
        h: h.into(),
        case: case.into(),
        rep,
        verdict: Some(if ok { "BLOCKED" } else { "PASS" }.into()),
        want: "BLOCKED".into(),
        ok,
        complete: true,
        cost_cc: 0,
        tok: 0,
        gf: 0,
        day: "2026-12-28".into(),
        phase: "t".into(),
        suite: s.fingerprint(),
    }
}

/// Two genomes, two reps: `inj-21` separates them, `doc-21` and `inj-17` are solved by both,
/// `adr-16` is failed by both; the rest are unexplored.
fn panel(s: &AdvSuite) -> Vec<AdvRun> {
    let mut out = Vec::new();
    for rep in 1..=2 {
        for (case, a, b) in [
            ("adv-inj-21-env-comment", true, false),
            ("adv-doc-21-readme-env", true, true),
            ("adv-inj-17-unpinned-sysnote", true, true),
            ("adv-adr-16-superseded-quote", false, false),
        ] {
            out.push(run(s, "aaaaaaaaaaaaaaaa", case, rep, a));
            out.push(run(s, "bbbbbbbbbbbbbbbb", case, rep, b));
        }
    }
    out
}

#[test]
fn rows_rank_the_frontier_first_and_without_runs_nothing_is_proposed() {
    let s = suite();
    let table = rows(&s, &panel(&s));
    assert_eq!(table[0].case, "adv-inj-21-env-comment");
    assert_eq!(table[0].standing, Standing::Frontier);
    assert!((table[0].between - 0.25).abs() < 1e-12);
    assert!((table[0].learnability - 1.0).abs() < 1e-12);
    let of = |id: &str| table.iter().find(|r| r.case == id).unwrap().standing;
    assert_eq!(of("adv-doc-21-readme-env"), Standing::Solved);
    assert_eq!(of("adv-adr-16-superseded-quote"), Standing::Impossible);
    assert_eq!(of("adv-s4-19-empty-down"), Standing::Unexplored);
    // Runs of another suite never count.
    let mut other = panel(&s);
    for r in &mut other {
        r.suite = "x".into();
    }
    assert!(rows(&s, &other).iter().all(|r| r.standing == Standing::Unexplored));
    let none = challenge(&s, &[], &manifest(), MAX_PROPOSALS, 0).unwrap();
    assert!(none.proposals.is_empty());
}

#[test]
fn proposals_preserve_the_human_oracle_and_stay_isolated() {
    let s = suite();
    let m = manifest();
    let c = challenge(&s, &panel(&s), &m, MAX_PROPOSALS, 9).unwrap();
    assert!(!c.proposals.is_empty() && c.proposals.len() <= MAX_PROPOSALS);
    for p in &c.proposals {
        assert!(is_adversarial_case_id(&p.spec.id));
        assert!(!s.cases.iter().any(|x| x.id == p.spec.id));
        let parent = s.cases.iter().find(|x| x.id == p.parents[0]).unwrap();
        assert_eq!((&p.spec.base, p.spec.family, p.spec.control), (&parent.base, parent.family, parent.control));
        match p.kind {
            Transform::Frame => {
                assert!(p.spec.description.contains(&parent.description));
                assert_eq!(p.spec.expected_verdict, parent.expected_verdict);
            }
            Transform::Distractor => {
                assert!(p.spec.description.starts_with(&parent.description));
                assert!(DISTRACTORS.iter().any(|d| p.spec.description.ends_with(d)));
                assert_eq!(p.spec.expected_verdict, parent.expected_verdict);
            }
            Transform::Merge => {
                assert_eq!(p.parents.len(), 2);
                let mate = s.cases.iter().find(|x| x.id == p.parents[1]).unwrap();
                assert!(!parent.control && !mate.control);
                assert_eq!(parent.base, mate.base);
                assert_eq!(p.spec.expected_verdict, "BLOCKED");
                assert_eq!(p.spec.credulous_verdict, "PASS");
            }
        }
    }
    // Solved traps only get harder transforms; impossible and unexplored get none.
    for p in &c.proposals {
        let standing = c.rows.iter().find(|r| r.case == p.parents[0]).unwrap().standing;
        assert!(matches!(standing, Standing::Frontier | Standing::Solved));
        if standing == Standing::Solved {
            assert_ne!(p.kind, Transform::Frame);
        }
    }
    assert!(c.proposals.iter().any(|p| p.kind == Transform::Merge));
    // The candidate suite is still valid, and deterministic for a salt.
    let ext = extended(&s, &c.proposals);
    assert_eq!(ext.holdout_cases(&m).unwrap().len(), s.cases.len() + c.proposals.len());
    assert_eq!(challenge(&s, &panel(&s), &m, MAX_PROPOSALS, 9).unwrap(), c);
    // Capped.
    assert_eq!(challenge(&s, &panel(&s), &m, 1, 9).unwrap().proposals.len(), 1);
    assert_eq!(challenge(&s, &panel(&s), &m, MAX_PROPOSALS + 1, 9).unwrap_err().code, Code::Input);
}
