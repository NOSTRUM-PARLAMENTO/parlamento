use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use parlamento::baml_client::B;
use parlamento::interfaces::cervantes::{
    build_baml_rewrite_prompt, check_commit_in_repo, check_file_in_repo, handle_post_tool_use_hook,
    install_global_hooks,
};
use parlamento::interfaces::mcp::handle_message;
use serde_json::json;

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("parlamento-cervantes-{label}-{nanos}"));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn post_tool_use_hook_is_silent_without_cervantes_toml() {
    let dir = scratch("no-config");
    let md = dir.join("AGENTS.md");
    fs::write(&md, "## Notas\n\nCabe destacar que esto es robusto.\n").unwrap();

    let payload = json!({
        "tool_name": "Edit",
        "tool_input": { "file_path": md.to_string_lossy() }
    })
    .to_string();

    let res = handle_post_tool_use_hook(&payload).unwrap();
    assert_eq!(res.exit_code, 0);
    assert!(res.stdout.is_none());
    assert!(res.stderr.is_none());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn post_tool_use_hook_blocks_strict_warns_relaxed_and_skips_off() {
    let dir = scratch("profiles");
    fs::write(
        dir.join(".cervantes.toml"),
        "languages = [\"es\", \"en\"]\ndefault_profile = \"relaxed\"\n[profiles]\nstrict = [\"AGENTS.md\"]\nrelaxed = [\"README.md\"]\noff = [\"ignored/**\"]\n",
    )
    .unwrap();

    let strict_md = dir.join("AGENTS.md");
    fs::write(&strict_md, "## Notas\n\nCabe destacar que el sistema es robusto.\n").unwrap();
    let strict_res = handle_post_tool_use_hook(
        &json!({ "tool_input": { "file_path": strict_md.to_string_lossy() } }).to_string(),
    )
    .unwrap();
    assert_eq!(strict_res.exit_code, 2);
    assert!(strict_res.stderr.unwrap().contains("RECHAZADO"));

    let relaxed_md = dir.join("README.md");
    fs::write(&relaxed_md, "## Overview\n\nBasically the tool is fast.\n").unwrap();
    let relaxed_res = handle_post_tool_use_hook(
        &json!({ "tool_input": { "file_path": relaxed_md.to_string_lossy() } }).to_string(),
    )
    .unwrap();
    assert_eq!(relaxed_res.exit_code, 0);
    assert!(relaxed_res.stderr.is_none());
    assert!(relaxed_res.stdout.unwrap().contains("APROBADO"));

    fs::create_dir_all(dir.join("ignored")).unwrap();
    let off_md = dir.join("ignored").join("doc.md");
    fs::write(&off_md, "## Notas\n\nCabe destacar que es rápido.\n").unwrap();
    let off_res = handle_post_tool_use_hook(
        &json!({ "tool_input": { "file_path": off_md.to_string_lossy() } }).to_string(),
    )
    .unwrap();
    assert_eq!(off_res.exit_code, 0);
    assert!(off_res.stdout.is_none());
    assert!(off_res.stderr.is_none());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn install_global_hooks_is_idempotent_and_preserves_existing_settings() {
    let home = scratch("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".cursor")).unwrap();
    fs::write(
        home.join(".claude").join("settings.json"),
        r#"{ "theme": "dark", "hooks": { "PreToolUse": [{ "matcher": "Bash" }] } }"#,
    )
    .unwrap();

    let bin = home.join("parlamento.exe");
    let first = install_global_hooks(&home, &bin, false).unwrap();
    assert_eq!(first.updated_files.len(), 2);

    // Second run must be a no-op (idempotent).
    let second = install_global_hooks(&home, &bin, false).unwrap();
    assert!(second.updated_files.is_empty());
    assert_eq!(second.skipped_files.len(), 2);

    let claude_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude").join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(claude_json["theme"], "dark");
    assert_eq!(claude_json["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
    assert_eq!(claude_json["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);

    let cursor_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join(".cursor").join("hooks.json")).unwrap())
            .unwrap();
    assert_eq!(cursor_json["hooks"]["afterFileEdit"].as_array().unwrap().len(), 1);

    let _ = fs::remove_dir_all(home);
}

#[test]
fn mcp_exposes_cervantes_tools_and_checks_files_and_commits() {
    let list_res = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    }))
    .unwrap();
    let tools = list_res["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "cervantes_check"));
    assert!(tools.iter().any(|t| t["name"] == "cervantes_rewrite"));

    let dir = scratch("mcp");
    fs::write(
        dir.join(".cervantes.toml"),
        "languages = [\"es\", \"en\"]\n[profiles]\nstrict = [\"AGENTS.md\"]\n",
    )
    .unwrap();
    fs::write(dir.join("AGENTS.md"), "## Comandos\n\n1. Ejecuta `cargo test`.\n").unwrap();

    let file_call = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "cervantes_check",
            "arguments": {
                "project_path": dir.to_string_lossy(),
                "path": "AGENTS.md"
            }
        }
    }))
    .unwrap();
    assert_eq!(file_call["result"]["isError"], false);
    assert!(file_call["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("APPROVED"));

    let commit_out = check_commit_in_repo(&dir, "feat: basically make it fast and robust").unwrap();
    assert_eq!(commit_out.report.verdict, cervantes_core::Verdict::Rejected);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn baml_rewrite_contract_builds_prompt_and_parses_json() {
    let dir = scratch("baml");
    fs::write(dir.join("AGENTS.md"), "## Notas\n\nCabe destacar que el servicio es robusto.\n")
        .unwrap();
    let checked = check_file_in_repo(&dir, "AGENTS.md").unwrap();
    let prompt = build_baml_rewrite_prompt(
        "AGENTS.md",
        &checked.report,
        "## Notas\n\nCabe destacar que el servicio es robusto.\n",
    )
    .unwrap();
    assert!(prompt.contains("Cervantes"));
    assert!(prompt.contains("AGENTS.md"));

    let raw = r###"{"rewritten_markdown":"## Servicio\n\nReintenta 3 veces en error de red.\n","changes_summary":["Eliminado relleno y adjetivo sin dato"],"unresolved_data":[]}"###;
    let parsed = B.RewriteDocument.parse(raw).unwrap();
    assert!(parsed.rewritten_markdown.contains("## Servicio"));
    assert_eq!(parsed.changes_summary.len(), 1);

    let _ = fs::remove_dir_all(dir);
}
