//! Acta (`parlamento prove`): una línea en verde, `archivo:línea` en rojo, sellos que no repiten.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use parlamento::engine::acta::{
    self, cargo_failures, cargo_summary, effective_hashes, package_args, tap_failures, Member,
    StepStatus,
};

const LIBTEST_STDOUT: &str = "\
running 3 tests
test ign ... ignored
test bad ... FAILED
test ok1 ... ok

failures:

---- bad stdout ----

thread 'bad' (808672) panicked at crates/demo/src/lib.rs:2:20:
assertion `left == right` failed: suma rota
  left: 3
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    bad

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

running 4 tests
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

const RUSTC_STDERR: &str = "\
   Compiling demo v0.1.0 (/tmp/demo)
warning: unused variable: `y`
error[E0308]: mismatched types
 --> crates/demo/src/lib.rs:1:32
  |
1 | fn ok1() { let x: u8 = \"a\"; }
  |                        ^^^ expected `u8`, found `&str`
error: test failed, to rerun pass `--lib`
error: could not compile `demo` (lib test) due to 1 previous error
error: 1 target failed:
";

#[test]
fn a_failing_test_is_one_line_with_its_location_and_message() {
    assert_eq!(
        cargo_failures(LIBTEST_STDOUT, ""),
        ["bad · crates/demo/src/lib.rs:2:20 · assertion `left == right` failed: suma rota · left: 3 · right: 2"]
    );
    assert_eq!(cargo_summary(LIBTEST_STDOUT), "5 ok, 1 ign");
    assert_eq!(cargo_summary("    Finished `dev` profile"), "ok");
}

#[test]
fn compile_errors_keep_the_location_and_drop_warnings_and_cargo_noise() {
    assert_eq!(
        cargo_failures("", RUSTC_STDERR),
        ["error[E0308]: mismatched types · crates/demo/src/lib.rs:1:32"]
    );
}

#[test]
fn node_tap_failures_are_named() {
    let tap = "TAP version 13\nok 1 - los JSON son válidos\nnot ok 2 - los enlaces locales existen\n  ---\n# pass 1\n# fail 1\n";
    assert_eq!(tap_failures(tap), ["los enlaces locales existen"]);
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn per_package_runs_only_the_stale_members_and_their_features() {
    let run = strings(&["cargo", "clippy", "--all-targets", "--", "-D", "dead_code"]);
    let features = strings(&["app/fixtures", "core/fixtures"]);
    let selected: BTreeSet<&str> = ["app"].into();
    assert_eq!(
        package_args(&run, &features, &selected, false),
        strings(&["cargo", "clippy", "--all-targets", "-p", "app", "--features", "app/fixtures", "--", "-D", "dead_code"])
    );
    let all: BTreeSet<&str> = ["app", "core"].into();
    assert_eq!(
        package_args(&strings(&["cargo", "test"]), &features, &all, true),
        strings(&["cargo", "test", "--workspace", "--features", "app/fixtures,core/fixtures"])
    );
}

#[test]
fn testigo_reopens_a_member_its_dependents_and_nothing_for_inert_paths() {
    let members = [
        Member { name: "core".into(), dir: "crates/core".into(), deps: vec![] },
        Member { name: "app".into(), dir: "agents/app".into(), deps: vec!["core".into()] },
        Member { name: "solo".into(), dir: "crates/solo".into(), deps: vec![] },
    ];
    let tree = |core: &str, docs: &str, lock: &str| {
        vec![
            ("Cargo.lock".to_string(), lock.to_string()),
            ("agents/app/src/main.rs".to_string(), "a1".to_string()),
            ("crates/core/src/lib.rs".to_string(), core.to_string()),
            ("crates/solo/src/lib.rs".to_string(), "s1".to_string()),
            ("docs/guide.md".to_string(), docs.to_string()),
        ]
    };
    let inert = strings(&["docs/"]);
    let base = effective_hashes(&members, &tree("c1", "d1", "l1"), &inert, "rustc 1");

    let docs = effective_hashes(&members, &tree("c1", "d2", "l1"), &inert, "rustc 1");
    assert_eq!(docs, base, "docs/ es inerte");

    let core = effective_hashes(&members, &tree("c2", "d1", "l1"), &inert, "rustc 1");
    assert_ne!(core["core"], base["core"]);
    assert_ne!(core["app"], base["app"], "app depende de core");
    assert_eq!(core["solo"], base["solo"]);

    let lock = effective_hashes(&members, &tree("c1", "d1", "l2"), &inert, "rustc 1");
    assert!(members.iter().all(|m| lock[&m.name] != base[&m.name]), "lo compartido reabre todo");

    let rustc = effective_hashes(&members, &tree("c1", "d1", "l1"), &inert, "rustc 2");
    assert!(members.iter().all(|m| rustc[&m.name] != base[&m.name]), "otro toolchain reabre todo");
}

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo(name: &str, steps: &str) -> Repo {
    let dir = std::env::temp_dir().join(format!("acta-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".parlamento")).unwrap();
    assert!(Command::new("git").arg("init").arg("-q").arg(&dir).status().unwrap().success());
    fs::write(dir.join(".parlamento/prove.toml"), steps).unwrap();
    fs::write(dir.join("a.txt"), "uno").unwrap();
    Repo(dir)
}

fn statuses(root: &Path) -> (bool, Vec<StepStatus>, String) {
    let acta = acta::prove(root, false).unwrap();
    (acta.ok, acta.steps.iter().map(|step| step.status).collect(), acta.line)
}

#[test]
fn a_green_acta_is_sealed_until_the_tree_changes() {
    let repo = repo("seal", "[[step]]\nname = \"git\"\nrun = [\"git\", \"--version\"]\n");
    let (ok, steps, line) = statuses(&repo.0);
    assert!(ok && line.starts_with("PASS acta ") && !line.contains('\n'), "{line}");
    assert_eq!(steps, [StepStatus::Pass]);

    let (_, steps, line) = statuses(&repo.0);
    assert_eq!(steps, [StepStatus::Sealed]);
    assert!(line.contains("git sellado (ok) · nada cambió"), "{line}");

    fs::write(repo.0.join("a.txt"), "dos").unwrap();
    assert_eq!(statuses(&repo.0).1, [StepStatus::Pass], "un cambio rompe el sello");
}

#[test]
fn a_step_with_inputs_only_reopens_when_those_inputs_change() {
    let repo = repo("inputs", "[[step]]\nname = \"lock\"\nrun = [\"git\", \"--version\"]\ninputs = [\"lock.json\"]\n");
    fs::write(repo.0.join("lock.json"), "1").unwrap();
    assert_eq!(statuses(&repo.0).1, [StepStatus::Pass]);
    fs::write(repo.0.join("a.txt"), "otro").unwrap();
    assert_eq!(statuses(&repo.0).1, [StepStatus::Sealed], "a.txt no es entrada");
    fs::write(repo.0.join("lock.json"), "2").unwrap();
    assert_eq!(statuses(&repo.0).1, [StepStatus::Pass]);
}

#[test]
fn a_red_step_stops_the_acta_is_never_sealed_and_points_to_its_log() {
    let repo = repo(
        "red",
        "[[step]]\nname = \"roto\"\nrun = [\"git\", \"acta-no-existe\"]\n\n[[step]]\nname = \"luego\"\nrun = [\"git\", \"--version\"]\n",
    );
    for _ in 0..2 {
        let (ok, steps, line) = statuses(&repo.0);
        assert!(!ok);
        assert_eq!(steps, [StepStatus::Fail, StepStatus::Pending]);
        assert!(line.starts_with("FAIL acta ") && line.contains("roto FALLA · luego pendiente"), "{line}");
        assert!(line.ends_with("log: .parlamento/acta/roto.log"), "{line}");
    }
    assert!(repo.0.join(".parlamento/acta/roto.log").is_file());
}

#[test]
fn the_config_rejects_ambiguous_steps() {
    let repo = repo("bad", "[[step]]\nname = \"x\"\nbuiltin = \"check\"\nrun = [\"git\"]\n");
    let error = acta::prove(&repo.0, false).unwrap_err();
    assert!(error.starts_with("E_ACTA:"), "{error}");
}
