use std::fs;
use std::path::Path;

use parlamento_graph::{
    compute_graph_hash, compute_rules_source_hash, compute_wasm_hash, load_graph, migrate_adrs,
    parse_adr_markdown, query_context, render_decision, save_graph, save_manifest,
    validate_manifest, ContextQuery, Decision, Edge, EdgeKind, Graph, Invariant,
    Manifest, ModuleNode, Scope,
};

fn sample_decision(id: &str, scope: Scope, tags: Vec<&str>) -> Decision {
    Decision {
        id: id.into(),
        slug: id.to_ascii_lowercase(),
        title: format!("Title {id}"),
        status: "Aceptado".into(),
        date: "2026-12-07".into(),
        scope,
        deciders: "Parlamento".into(),
        extra_metadata: Vec::new(),
        context: "Contexto breve.".into(),
        decision: "Decisión concreta.".into(),
        alternatives_considered: String::new(),
        consequences: "Consecuencias.".into(),
        references: String::new(),
        extra_sections: Vec::new(),
        section_order: vec![
            "Context".into(),
            "Decision".into(),
            "Consequences".into(),
        ],
        tags: tags.into_iter().map(String::from).collect(),
    }
}

#[test]
fn canonical_hash_is_deterministic_across_insertion_order() {
    let mut g1 = Graph::default();
    g1.decisions.insert(
        "ADR-0002".into(),
        sample_decision("ADR-0002", Scope::Global, vec!["rust", "baml"]),
    );
    g1.decisions.insert(
        "ADR-0001".into(),
        sample_decision("ADR-0001", Scope::Module, vec!["baml", "rust"]),
    );
    g1.edges.push(Edge {
        from: "ADR-0002".into(),
        to: "ADR-0001".into(),
        kind: EdgeKind::Supersedes,
    });
    g1.edges.push(Edge {
        from: "ADR-0001".into(),
        to: "mod-a".into(),
        kind: EdgeKind::Constrains,
    });

    let mut g2 = Graph::default();
    g2.decisions.insert(
        "ADR-0001".into(),
        sample_decision("ADR-0001", Scope::Module, vec!["rust", "baml"]),
    );
    g2.decisions.insert(
        "ADR-0002".into(),
        sample_decision("ADR-0002", Scope::Global, vec!["baml", "rust"]),
    );
    g2.edges.push(Edge {
        from: "ADR-0001".into(),
        to: "mod-a".into(),
        kind: EdgeKind::Constrains,
    });
    g2.edges.push(Edge {
        from: "ADR-0002".into(),
        to: "ADR-0001".into(),
        kind: EdgeKind::Supersedes,
    });

    assert_eq!(g1.canonical_toml().unwrap(), g2.canonical_toml().unwrap());
    assert_eq!(compute_graph_hash(&g1).unwrap(), compute_graph_hash(&g2).unwrap());
}

#[test]
fn decision_without_scope_is_rejected() {
    let raw = r#"
id = "ADR-9999"
slug = "no-scope"
title = "Missing scope"
status = "Aceptado"
date = "2026-12-07"
deciders = "test"
"#;
    let err = toml::from_str::<Decision>(raw).unwrap_err();
    assert!(err.to_string().contains("scope"));
}

#[test]
fn fence_aware_parser_ignores_headings_inside_code_blocks() {
    let md = "\
# ADR-0099: Fence test

**Date:** 2026-12-07
**Status:** Aceptado
**Deciders:** test

## Context

Texto con bloque:

```markdown
## Not A Section
# Neither
```

~~~text
## Also Not A Section
~~~

## Decision

Solo dos secciones reales.
";
    let (dec, _) = parse_adr_markdown("0099-fence-test.md", md).unwrap();
    assert_eq!(dec.section_order, vec!["Context", "Decision"]);
    assert!(dec.context.contains("## Not A Section"));
    assert!(dec.context.contains("## Also Not A Section"));

    let rendered = render_decision(&dec);
    let (reparsed, _) = parse_adr_markdown("0099-fence-test.md", &rendered).unwrap();
    assert_eq!(dec.section_order, reparsed.section_order);
    assert_eq!(dec.context, reparsed.context);
    assert_eq!(dec.decision, reparsed.decision);
}

#[test]
fn manifest_detects_rules_source_and_wasm_staleness() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let mut graph = Graph::default();
    graph.decisions.insert(
        "ADR-0001".into(),
        sample_decision("ADR-0001", Scope::Global, vec!["rust"]),
    );
    let graph_hash = save_graph(root, &graph).unwrap();

    let rules_src = root.join(".parlamento").join("rules").join("src");
    fs::create_dir_all(&rules_src).unwrap();
    fs::write(root.join(".parlamento/rules/Cargo.toml"), "[package]\nname=\"r\"\n").unwrap();
    fs::write(rules_src.join("lib.rs"), "pub fn ok() {}\n").unwrap();

    let wasm_path = root.join(".parlamento/rules.wasm");
    fs::write(&wasm_path, b"\0asm\x01\0\0\0").unwrap();

    let manifest = Manifest {
        schema_version: 1,
        graph_hash,
        rules_source_hash: compute_rules_source_hash(&root.join(".parlamento/rules")).unwrap(),
        wasm_hash: compute_wasm_hash(&wasm_path).unwrap(),
        wasm_path: ".parlamento/rules.wasm".into(),
    };
    save_manifest(root, &manifest).unwrap();

    assert!(validate_manifest(root).is_ok());

    // Edit rule source -> E_RULES_STALE
    fs::write(rules_src.join("lib.rs"), "pub fn changed() {}\n").unwrap();
    let err = validate_manifest(root).unwrap_err();
    assert_eq!(err.code(), "E_RULES_STALE");

    // Restore source, alter wasm -> E_RULES_STALE
    fs::write(rules_src.join("lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(&wasm_path, b"\0asm\x01\0\0\x01").unwrap();
    let err2 = validate_manifest(root).unwrap_err();
    assert_eq!(err2.code(), "E_RULES_STALE");
}

#[test]
fn context_query_includes_globals_and_reports_truncation() {
    let mut graph = Graph::default();
    graph.decisions.insert(
        "ADR-0001".into(),
        sample_decision("ADR-0001", Scope::Global, vec!["core"]),
    );
    graph.decisions.insert(
        "ADR-0002".into(),
        sample_decision("ADR-0002", Scope::Module, vec!["ui"]),
    );
    graph.decisions.insert(
        "ADR-0003".into(),
        sample_decision("ADR-0003", Scope::Module, vec!["ui"]),
    );
    graph.modules.insert(
        "mod-ui".into(),
        ModuleNode {
            id: "mod-ui".into(),
            name: "ui".into(),
            paths: vec!["src/ui".into()],
            tags: vec!["ui".into()],
            description: "UI".into(),
        },
    );
    graph.edges.push(Edge {
        from: "ADR-0002".into(),
        to: "mod-ui".into(),
        kind: EdgeKind::Constrains,
    });
    graph.invariants.insert(
        "INV-0001".into(),
        Invariant {
            id: "INV-0001".into(),
            title: "No secrets".into(),
            scope: Scope::Global,
            rule_id: "no-secrets".into(),
            severity: "error".into(),
            tags: vec!["security".into()],
            description: "Block secrets".into(),
        },
    );

    // Query unlinked path -> still gets globals
    let res = query_context(
        &graph,
        &ContextQuery {
            paths: vec!["unlinked/file.rs".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.nodes.len(), 2);
    assert_eq!(res.nodes[0].id, "ADR-0001");
    assert_eq!(res.nodes[1].id, "INV-0001");
    assert!(!res.truncated);

    // Query with tight budget that fits globals + 1 module node, omits the other
    let full = query_context(
        &graph,
        &ContextQuery {
            paths: vec!["src/ui/button.rs".into()],
            topics: vec!["ui".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(full.total_matched, 4);

    let tight = query_context(
        &graph,
        &ContextQuery {
            paths: vec!["src/ui/button.rs".into()],
            topics: vec!["ui".into()],
            max_bytes: Some(full.bytes_used - 20),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tight.truncated);
    assert_eq!(tight.total_matched, 4);
    assert_eq!(tight.omitted_ids, vec!["ADR-0003"]);

    // Budget too small for globals -> explicit error
    let too_small = query_context(
        &graph,
        &ContextQuery {
            max_bytes: Some(50),
            ..Default::default()
        },
    );
    assert!(too_small.is_err());
    assert!(too_small.unwrap_err().to_string().contains("E_CONTEXT_BUDGET"));
}

#[test]
fn lossless_roundtrip_on_existing_repo_adrs_if_present() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let adr_dir = repo_root.join("docs").join("adr");
    if !adr_dir.is_dir() {
        return;
    }

    let mut graph = Graph::default();
    let count = migrate_adrs(&adr_dir, &mut graph).unwrap();
    if count == 0 {
        // After P1-13 deletion, verify saved graph in .parlamento/graph/ round-trips cleanly
        if repo_root.join(".parlamento/graph").is_dir() {
            let loaded = load_graph(repo_root).unwrap();
            assert!(!loaded.decisions.is_empty());
            for dec in loaded.decisions.values() {
                let rendered = render_decision(dec);
                let (reparsed, _) =
                    parse_adr_markdown(&format!("{}-{}.md", dec.id, dec.slug), &rendered).unwrap();
                assert_eq!(dec.section_order, reparsed.section_order);
                assert_eq!(dec.context, reparsed.context);
                assert_eq!(dec.decision, reparsed.decision);
                assert_eq!(dec.alternatives_considered, reparsed.alternatives_considered);
                assert_eq!(dec.consequences, reparsed.consequences);
                assert_eq!(dec.references, reparsed.references);
                assert_eq!(dec.extra_sections, reparsed.extra_sections);
            }
        }
        return;
    }

    assert!(count >= 13);
    for entry in fs::read_dir(&adr_dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if !name.ends_with(".md") || name == "README.md" {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let (orig, _) = parse_adr_markdown(name, &raw).unwrap();
        let rendered = render_decision(&orig);
        let (reparsed, _) = parse_adr_markdown(name, &rendered).unwrap();
        assert_eq!(orig.id, reparsed.id, "id mismatch in {name}");
        assert_eq!(orig.title, reparsed.title, "title mismatch in {name}");
        assert_eq!(orig.status, reparsed.status, "status mismatch in {name}");
        assert_eq!(orig.date, reparsed.date, "date mismatch in {name}");
        assert_eq!(orig.deciders, reparsed.deciders, "deciders mismatch in {name}");
        assert_eq!(orig.section_order, reparsed.section_order, "section_order mismatch in {name}");
        assert_eq!(orig.context, reparsed.context, "context mismatch in {name}");
        assert_eq!(orig.decision, reparsed.decision, "decision mismatch in {name}");
        assert_eq!(
            orig.alternatives_considered, reparsed.alternatives_considered,
            "alternatives mismatch in {name}"
        );
        assert_eq!(orig.consequences, reparsed.consequences, "consequences mismatch in {name}");
        assert_eq!(orig.references, reparsed.references, "references mismatch in {name}");
        assert_eq!(orig.extra_sections, reparsed.extra_sections, "extra_sections mismatch in {name}");
    }
}

#[test]
fn query_bytes_used_matches_serde_json_with_escapes_and_unicode() {
    let mut graph = Graph::default();
    let mut dec = sample_decision("ADR-0042", Scope::Global, vec!["rust", "quote\"tag"]);
    dec.title = "Título con \"comillas\", \\barra\\ y\ttab".into();
    dec.decision = "Resumen con \u{0007} control y UTF-8 áéíóú…".into();
    graph.decisions.insert(dec.id.clone(), dec);

    let by_id = query_context(
        &graph,
        &ContextQuery {
            id: Some("ADR-0042".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let expected_id_bytes = serde_json::to_vec(&by_id.nodes[0]).unwrap().len();
    assert_eq!(by_id.bytes_used, expected_id_bytes);

    let by_list = query_context(&graph, &ContextQuery::default()).unwrap();
    let expected_list_bytes = 2 + serde_json::to_vec(&by_list.nodes[0]).unwrap().len() + 1;
    assert_eq!(by_list.bytes_used, expected_list_bytes);
}
