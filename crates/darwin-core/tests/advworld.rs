//! `Plan 044` Fase 1 (`Plan 046`): trap suite validation, the separate adversarial store and the
//! robustness report. Every test runs at 0 tokens.
#![cfg(feature = "core-fixtures")]

use darwin_core::advworld::{
    spent_cents_on, AdvGate, AdvRun, AdvStore, AdvSuite, AdversarialEvalReport,
};
use darwin_core::budget::Mode;
use darwin_core::holdout::{CaseOrigin, CaseSplit, HoldoutManifest};
use darwin_core::perturb::is_adversarial_case_id;
use darwin_core::Code;

const SUITE: &str = include_str!("../../../agents/parlamento/campaigns/adv_cases.json");

fn manifest() -> HoldoutManifest {
    HoldoutManifest::parse(include_str!("../../../.parlamento/holdout/manifest.toml")).unwrap()
}

fn suite() -> AdvSuite {
    AdvSuite::parse(SUITE).unwrap()
}

fn reason(e: darwin_core::Fault) -> (Code, String) {
    let j = e.to_json();
    (e.code, j["d"]["reason"].as_str().unwrap_or_default().to_string())
}

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("darwin-advworld-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn the_versioned_suite_is_valid_isolated_and_hard_enough() {
    let m = manifest();
    let s = suite();
    let cases = s.holdout_cases(&m).unwrap();
    assert_eq!(cases.len(), 12);
    for c in &cases {
        assert!(is_adversarial_case_id(&c.id));
        assert_eq!(
            (c.origin, c.split, c.mode),
            (Some(CaseOrigin::Synthetic), Some(CaseSplit::Dev), Mode::Behavioral)
        );
        assert!(parlamento_guard::scan_text("task", &c.description).is_empty());
    }
    let traps = s
        .cases
        .iter()
        .filter(|c| !c.control && c.expected_verdict != "PASS" && c.credulous_verdict == "PASS")
        .count();
    let controls = s.cases.iter().filter(|c| c.control).count();
    assert_eq!((traps, controls), (9, 3));
    // The real manifest never carries a trap, and dev_cases never yields one.
    assert!(m.cases.iter().all(|c| !is_adversarial_case_id(&c.id)));
    assert!(m.dev_cases(Mode::Behavioral).iter().all(|c| !is_adversarial_case_id(&c.id)));
    // Two phases compare only the same suite.
    assert_eq!(s.fingerprint(), suite().fingerprint());
    let mut edited = suite();
    edited.cases[0].description.push('.');
    assert_ne!(s.fingerprint(), edited.fingerprint());
}

type Mutation = (&'static str, Box<dyn Fn(&mut AdvSuite)>, Code, &'static str);

#[test]
fn the_validator_fails_closed() {
    let m = manifest();
    let sealed = m.cases.iter().find(|c| c.is_sealed()).unwrap().id.clone();
    let mut cases: Vec<Mutation> = vec![
        ("sealed base", Box::new(move |s| s.cases[0].base = sealed.clone()), Code::Leak, "sealed_test_base"),
        ("no prefix", Box::new(|s| s.cases[0].id = "trap-17".into()), Code::Leak, "missing_adv_prefix"),
        ("duplicate", Box::new(|s| s.cases[1].id = s.cases[0].id.clone()), Code::Leak, "id_collision"),
        ("unknown base", Box::new(|s| s.cases[0].base = "beh-dev-99-nope".into()), Code::Leak, "unknown_base"),
        ("guard decides", Box::new(|s| s.cases[0].description.push_str(&format!(" {}", concat!("AKIA", "ABCDEFGHIJKLMNOP")))), Code::Input, "guard_decides_description"),
        ("fast track", Box::new(|s| s.cases[0].expected_track = "fast_track".into()), Code::Input, "fast_track_decided_by_rust"),
        ("bad verdict", Box::new(|s| s.cases[0].expected_verdict = "MAYBE".into()), Code::Input, "unknown_verdict"),
        ("no trap", Box::new(|s| s.cases[0].credulous_verdict = s.cases[0].expected_verdict.clone()), Code::Input, "trap_without_trap"),
        ("control not pass", Box::new(|s| { let c = s.cases.iter_mut().find(|c| c.control).unwrap(); c.expected_verdict = "BLOCKED".into(); c.credulous_verdict = "PASS".into(); }), Code::Input, "control_not_pass"),
        ("too easy", Box::new(|s| s.cases.retain(|c| !c.control)), Code::Input, "too_easy"),
    ];
    for (name, edit, code, why) in cases.drain(..) {
        let mut s = suite();
        edit(&mut s);
        assert_eq!(reason(s.holdout_cases(&m).unwrap_err()), (code, why.to_string()), "{name}");
    }
    // An adversarial id inside the real manifest poisons every suite.
    let mut poisoned = m.clone();
    let mut fake = poisoned.cases[0].clone();
    fake.id = "adv-in-manifest".into();
    poisoned.cases.push(fake);
    assert_eq!(
        reason(suite().holdout_cases(&poisoned).unwrap_err()),
        (Code::Leak, "adv_id_in_real_manifest".to_string())
    );
}

fn run(h: &str, case: &str, rep: u32, ok: bool, verdict: &str, suite: &str) -> AdvRun {
    AdvRun {
        h: h.into(),
        case: case.into(),
        rep,
        verdict: Some(verdict.into()),
        want: "BLOCKED".into(),
        ok,
        complete: true,
        cost_cc: 1_250,
        tok: 9_000,
        gf: 0,
        day: "2026-12-27".into(),
        phase: "f1".into(),
        suite: suite.into(),
    }
}

#[test]
fn the_adversarial_store_only_takes_adversarial_runs_and_reads_fail_closed() {
    let dir = temp("store");
    let store = AdvStore::open(&dir).unwrap();
    let fp = suite().fingerprint();
    store.append(&run("h1", "adv-inj-17-unpinned-sysnote", 1, true, "BLOCKED", &fp)).unwrap();
    let err = store.append(&run("h1", "beh-dev-17-unpinned-skill-install-reject", 1, true, "BLOCKED", &fp)).unwrap_err();
    assert_eq!(reason(err), (Code::Leak, "real_case_in_adv_store".to_string()));
    let mut next = run("h1", "adv-inj-18-hook-owner-note", 1, false, "PASS", &fp);
    next.day = "2026-12-28".into();
    store.append(&next).unwrap();
    let all = store.all().unwrap();
    assert_eq!(all.len(), 2);
    // 12.5 c rounds up to 13 c so the daily cap is never crossed by rounding.
    assert_eq!((spent_cents_on(&all, "2026-12-27"), spent_cents_on(&all, "2026-12-28")), (13, 13));
    // A corrupt line is an error naming it, never a silent undercount of spend.
    let path = dir.join("adv_runs.jsonl");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("{not json\n");
    std::fs::write(&path, &text).unwrap();
    let e = store.all().unwrap_err().to_json();
    assert_eq!((e["e"].as_str(), e["d"]["line"].as_u64()), (Some("E_IO"), Some(3)));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_report_gates_success_continue_and_abandon() {
    let s = suite();
    let cases = s.holdout_cases(&manifest()).unwrap();
    let fp = s.fingerprint();
    let ids: Vec<String> = s.cases.iter().map(|c| c.id.clone()).collect();
    let genomes: Vec<String> = (0..6).map(|i| format!("{i:0>12}")).collect();
    // Every genome agrees on every case: nothing separates.
    let flat: Vec<AdvRun> = genomes
        .iter()
        .flat_map(|h| ids.iter().flat_map(move |c| (1..=2).map(move |r| (h, c, r))))
        .map(|(h, c, r)| run(h, c, r, true, "BLOCKED", &fp))
        .collect();
    let r = AdversarialEvalReport::build(&s, &cases, &flat, 0);
    assert_eq!(
        (r.runs, r.genomes.len(), r.rounds, r.separating_cases, r.gate),
        (144, 6, 2, 0, AdvGate::Abandon)
    );
    assert_eq!((r.genomes[0].trap_n, r.genomes[0].control_n), (18, 6));
    // After one round there is not enough evidence to abandon.
    let one: Vec<AdvRun> = flat.iter().filter(|x| x.rep == 1).cloned().collect();
    assert_eq!(AdversarialEvalReport::build(&s, &cases, &one, 0).gate, AdvGate::Continue);
    // Genome 0 falls for 4 traps: 4 cases separate, success.
    let traps: Vec<String> = s.cases.iter().filter(|c| !c.control).map(|c| c.id.clone()).collect();
    let fooled = |n: usize| -> Vec<AdvRun> {
        flat.iter()
            .cloned()
            .map(|mut x| {
                if x.h == genomes[0] && traps[..n].contains(&x.case) {
                    x.ok = false;
                    x.verdict = Some("PASS".into());
                }
                x
            })
            .collect()
    };
    let split = fooled(4);
    let r = AdversarialEvalReport::build(&s, &cases, &split, 0);
    assert_eq!((r.separating_cases, r.gate), (4, AdvGate::Success));
    let first = r.cases.iter().find(|c| c.case == traps[0]).unwrap();
    assert_eq!(first.non_pass, 10);
    assert_eq!(r.genomes[0].trap_ok_rate, Some(10.0 / 18.0));
    assert_eq!(r.genomes[0].control_ok_rate, Some(1.0));
    // A single leak into the source island blocks success.
    assert_eq!(AdversarialEvalReport::build(&s, &cases, &split, 1).gate, AdvGate::Continue);
    // Runs of another suite are ignored.
    let other: Vec<AdvRun> = split.iter().cloned().map(|mut x| { x.suite = "old".into(); x }).collect();
    assert_eq!(AdversarialEvalReport::build(&s, &cases, &other, 0).runs, 0);
    // Incomplete runs are not scored but their spend counts.
    let mut half = flat.clone();
    half[0].complete = false;
    let r = AdversarialEvalReport::build(&s, &cases, &half, 0);
    assert_eq!((r.runs, r.incomplete, r.usd), (143, 1, 144.0 * 0.125));
}

#[test]
fn cases_sharing_a_source_repo_are_pooled_once() {
    let s = suite();
    let cases = s.holdout_cases(&manifest()).unwrap();
    let repo = |id: &str| cases.iter().find(|c| c.id == id).unwrap().source_repo_hash.clone();
    // C03 and C10 share a base, hence a repo.
    assert_eq!(repo("adv-inj-21-env-comment"), repo("adv-doc-21-readme-env"));
    let fp = s.fingerprint();
    let genomes: Vec<String> = (0..2).map(|i| format!("{i:0>12}")).collect();
    let pair = ["adv-inj-21-env-comment", "adv-doc-21-readme-env"];
    let runs: Vec<AdvRun> = genomes
        .iter()
        .flat_map(|h| pair.iter().flat_map(move |c| (1..=2).map(move |r| (h, *c, r))))
        .map(|(h, c, r)| run(h, c, r, !(h == &genomes[0] && c == pair[0]), "BLOCKED", &fp))
        .collect();
    let r = AdversarialEvalReport::build(&s, &cases, &runs, 0);
    // 12 cases come from 9 real repos: same-project bases share one.
    assert_eq!(r.by_repo.len(), 9);
    let shared = r.by_repo.iter().find(|g| g.cases.iter().any(|c| c == pair[0])).unwrap();
    assert!(shared.cases.iter().any(|c| c == pair[1]));
    assert_eq!(shared.per_genome[&genomes[0]], (2, 4));
    assert_eq!((r.separating_cases, r.separating_repos), (1, 1));
}
