use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use parlamento::output::export::{is_hard_excluded, run_export, ExportOptions};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(label: &str) -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "parlamento-export-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn hard_exclusions_block_private_context_and_secrets() {
    for blocked in [
        "CLAUDE.md",
        "CLAUDE.local.md",
        "AGENTS.md",
        "MEMORY.md",
        "ARCHIVE.md",
        "logs.md",
        "quizas.md",
        ".env",
        ".env.local",
        "agents/inquisitor/.env",
        "docs/architecture.md",
        ".parlamento/graph/nodes/decisions/adr-0001.toml",
        ".parlamento/holdout/manifest.toml",
        "logs/mockup/index.html",
        "certs/private.pem",
        "keys/id_ed25519",
    ] {
        assert!(is_hard_excluded(blocked), "debió excluir {blocked}");
    }

    for allowed in [
        "crates/parlamento-guard/src/lib.rs",
        "agents/parlamento/Cargo.toml",
        "README.md",
        "CONTRIBUTING.md",
        ".env.example",
    ] {
        assert!(!is_hard_excluded(allowed), "no debió excluir {allowed}");
    }
}

#[test]
fn export_rewrites_deps_passes_clean_fixture_and_blocks_dirty_fixtures() {
    let repo = scratch("src");
    let out = scratch("out");

    fs::create_dir_all(repo.join(".parlamento")).unwrap();
    fs::create_dir_all(repo.join("crates/demo/src")).unwrap();
    fs::create_dir_all(repo.join("export/demo")).unwrap();

    fs::write(
        repo.join(".parlamento/export.toml"),
        r#"
[repos.demo]
version = "0.1.0"
workspace_members = ["crates/demo"]
include = ["crates/demo/**"]
overlay_dir = "export/demo"

[repos.demo.rewrite_deps.parlamento-guard]
git = "https://github.com/NOSTRUM-PARLAMENTO/parlamento"
tag = "v0.1.0"
"#,
    )
    .unwrap();

    fs::write(
        repo.join("crates/demo/Cargo.toml"),
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2021"

[dependencies]
parlamento-guard = { path = "../parlamento-guard" }
"#,
    )
    .unwrap();
    fs::write(repo.join("crates/demo/src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    fs::write(repo.join("export/demo/README.md"), "# Demo\n\nContact: me@dakuar.com\n").unwrap();

    // Clean fixture must succeed and rewrite path dep to git+tag.
    let report = run_export(&ExportOptions {
        repo_root: repo.clone(),
        target_repo: "demo".into(),
        out_dir: out.clone(),
        dry_run: true,
        receipt_path: None,
        manifest_path: None,
    })
    .unwrap();
    assert_eq!(report.guard_findings, 0);
    let rewritten = fs::read_to_string(out.join("crates/demo/Cargo.toml")).unwrap();
    assert!(rewritten.contains("NOSTRUM-PARLAMENTO/parlamento"));
    assert!(rewritten.contains("v0.1.0"));
    assert!(!rewritten.contains("../parlamento-guard"));

    // Dirty overlay with AGENTS.md must fail.
    fs::write(repo.join("export/demo/AGENTS.md"), "# forbidden").unwrap();
    let err = run_export(&ExportOptions {
        repo_root: repo.clone(),
        target_repo: "demo".into(),
        out_dir: out.clone(),
        dry_run: true,
        receipt_path: None,
        manifest_path: None,
    })
    .unwrap_err();
    assert!(err.contains("AGENTS.md"), "error inesperado: {err}");
    fs::remove_file(repo.join("export/demo/AGENTS.md")).unwrap();

    // Dirty code with leaked token must fail guard --publish.
    fs::write(
        repo.join("crates/demo/src/lib.rs"),
        concat!("pub const K: &str = \"gh", "p_1234567890abcdef1234567890abcdef1234\";\n"),
    )
    .unwrap();
    let err = run_export(&ExportOptions {
        repo_root: repo.clone(),
        target_repo: "demo".into(),
        out_dir: out.clone(),
        dry_run: true,
        receipt_path: None,
        manifest_path: None,
    })
    .unwrap_err();
    assert!(err.contains("E_GUARD_PUBLISH"), "error inesperado: {err}");

    let _ = fs::remove_dir_all(repo);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn hard_exclusion_handles_non_ascii_names_without_panicking() {
    // Regresión: el corte por índice de bytes en `&str` entraba en pánico con `ñpem`.
    for name in ["ñpem", "año.pem", "ñ", "é.env.x", "docs/ñkey"] {
        let _ = is_hard_excluded(name);
    }
    assert!(is_hard_excluded("año.PEM"));
    assert!(!is_hard_excluded("ñpem"));
}

#[test]
fn hard_exclusion_is_segment_based_and_case_insensitive() {
    for blocked in [
        "docs/a.md", "DOCS/a.md", "x/Docs/a.md", "docs\\a.md", "./docs/a.md", "a/target/b", "logs/x",
        ".parlamento/graph/n.toml", ".PARLAMENTO/Holdout/x", "a/.runs/s", "node_modules/p",
        // Cierre por exceso deliberado: un archivo con ese nombre exacto también se excluye.
        "docs", "a/logs", "target/",
        "x/.ENV", ".env.local", "k.PEM", "id_rsa", "a/AGENTS.md",
    ] {
        assert!(is_hard_excluded(blocked), "debió excluir {blocked}");
    }
    for allowed in ["documents/a.md", "mydocs/a.md", "a/logsx", "targets/x", ".env.example", "src/lib.rs", "docs.md"] {
        assert!(!is_hard_excluded(allowed), "no debió excluir {allowed}");
    }
}
