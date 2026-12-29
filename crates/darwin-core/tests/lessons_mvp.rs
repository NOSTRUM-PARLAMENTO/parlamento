use std::time::{SystemTime, UNIX_EPOCH};

use darwin_core::lessons::{
    LessonStatus, LessonStore, SignatureKind, MAX_CONTEXT_CHARS, MAX_CONTEXT_LESSONS, TTL_SECS,
};
use darwin_core::Code;

fn temp_outside_git(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("parlamento_lessons_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn l02_l05_l06_external_store_privacy_exact_match_and_deterministic_purge() {
    let dir = temp_outside_git("mvp");

    // L-02: rejects path inside Git worktree. The fixture brings its own `.git` because the
    // exported tree is tested before it becomes a repository.
    let worktree = dir.join("worktree");
    std::fs::create_dir_all(worktree.join(".git")).unwrap();
    let inside_git = worktree.join("lessons.jsonl");
    assert_eq!(LessonStore::open(&inside_git).unwrap_err().code, Code::Leak);

    let store_path = dir.join("lessons.jsonl");
    let store = LessonStore::open(&store_path).unwrap();

    // L-02: persisted local salt produces identical project_hash across reopens.
    let repo_a = dir.join("ProjectAlphaSecret");
    let repo_b = dir.join("ProjectBetaClean");
    let h1 = store.project_hash(&repo_a).unwrap();
    let store2 = LessonStore::open(&store_path).unwrap();
    let h2 = store2.project_hash(&repo_a).unwrap();
    assert_eq!(h1, h2);
    assert_ne!(h1, store2.project_hash(&repo_b).unwrap());

    // L-02: blocks origin repo basename leak in remedy and non-generic path_glob.
    assert_eq!(
        store
            .add(
                &repo_a,
                LessonStatus::Active,
                SignatureKind::Topic,
                "security",
                "En ProjectAlphaSecret siempre validar env",
                1_000,
            )
            .unwrap_err()
            .code,
        Code::Leak
    );
    assert_eq!(
        store
            .add(
                &repo_a,
                LessonStatus::Active,
                SignatureKind::PathGlob,
                "src/billing/private/*.rs",
                "Usar enteros para montos",
                1_000,
            )
            .unwrap_err()
            .code,
        Code::Leak
    );

    // L-05: cross-project A -> B clean lesson with exact match only and <= 3 / <= 600 chars.
    let l_rs = store
        .add(
            &repo_a,
            LessonStatus::Active,
            SignatureKind::PathGlob,
            "**/*.rs",
            "Evitar literales de rutas home en pruebas; usar concat!.",
            1_000,
        )
        .unwrap();
    let l_cmd = store
        .add(
            &repo_a,
            LessonStatus::Active,
            SignatureKind::Command,
            "cargo test",
            "Verificar CARGO_TARGET_DIR aislado al correr suites concurrentes.",
            1_000,
        )
        .unwrap();
    let _l_err = store
        .add(
            &repo_a,
            LessonStatus::Active,
            SignatureKind::ErrorRegex,
            "e_rules_stale",
            "Recompilar .parlamento/rules.wasm con parlamento rules build.",
            1_000,
        )
        .unwrap();

    // Unrelated query returns [].
    assert!(store
        .match_context(&["README.md".to_string()], &["unrelated".to_string()])
        .unwrap()
        .is_empty());

    // Exact path_glob match in project B leaks zero bytes of ProjectAlphaSecret.
    let ctx = store
        .match_context(&["crates/core/src/lib.rs".to_string()], &[])
        .unwrap();
    assert_eq!(ctx.len(), 1);
    assert_eq!(ctx[0].id, l_rs.id);
    assert!(ctx.len() <= MAX_CONTEXT_LESSONS);
    assert!(ctx[0].remedy.len() <= MAX_CONTEXT_CHARS);
    assert!(!ctx[0].remedy.to_ascii_lowercase().contains("projectalphasecret"));

    // Command & ErrorRegex trigger exclusively on failures.
    let fail_cmd = store.match_failure("cargo test --workspace", "").unwrap();
    assert_eq!(fail_cmd.len(), 1);
    assert_eq!(fail_cmd[0].id, l_cmd.id);
    let fail_err = store.match_failure("", "E_RULES_STALE mismatch").unwrap();
    assert_eq!(fail_err.len(), 1);

    // L-06: noisy lesson (shown >= 5, prevented == 0) and dismissed >= 2 purged deterministically.
    for _ in 0..4 {
        let _ = store
            .match_context(&["src/main.rs".to_string()], &[])
            .unwrap();
    }
    store.dismiss(&l_cmd.id).unwrap();
    store.dismiss(&l_cmd.id).unwrap();

    let report = store.purge(1_000 + TTL_SECS + 10).unwrap();
    assert_eq!(report.removed_noise, 2); // l_rs (shown=5, prevented=0) and l_cmd (dismissed=2)
    assert_eq!(report.removed_ttl, 1); // _l_err expired after 180d without prevention
    assert_eq!(report.after, 0);

    // Idempotent second purge.
    let report2 = store.purge(1_000 + TTL_SECS + 10).unwrap();
    assert_eq!(report2.after, 0);

    let _ = std::fs::remove_dir_all(&dir);
}
