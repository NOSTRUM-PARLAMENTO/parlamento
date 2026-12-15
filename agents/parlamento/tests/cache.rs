use std::fs;
#[cfg(feature = "core-fixtures")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use parlamento::engine::cache::{
    extract_keywords, hash_touched_paths, list_precedents, lookup_check, lookup_receipt,
    search_precedents, store_check, store_precedent, store_receipt, CachedReceipt, CheckCacheKey,
    PrecedentEntry, ReceiptCacheKey, CHECK_CACHE_CAP, CHECK_CACHE_FILE, PRECEDENTS_CAP,
};
#[cfg(feature = "core-fixtures")]
use parlamento::engine::graph_ops::{check_project, graph_ram_cache_len, query_project_context};
use parlamento::engine::graph_ops::CheckReport;
use parlamento::engine::wasm::RuleVerdict;
#[cfg(feature = "core-fixtures")]
use parlamento_graph::ContextQuery;

static NEXT: AtomicU32 = AtomicU32::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_report(ok: bool) -> CheckReport {
    CheckReport {
        ok,
        graph_hash: "g1".into(),
        rules_source_hash: "r1".into(),
        wasm_hash: "w1".into(),
        passed: if ok { 7 } else { 6 },
        failed: if ok { 0 } else { 1 },
        verdicts: vec![RuleVerdict {
            rule_id: "inv-test".into(),
            adr_id: "ADR-0014".into(),
            status: if ok { "PASS".into() } else { "FAIL".into() },
            message: "ok".into(),
        }],
        cached: false,
    }
}

fn sample_key(tag: &str) -> CheckCacheKey {
    CheckCacheKey {
        graph_hash: format!("g-{tag}"),
        rules_source_hash: "r1".into(),
        wasm_hash: "w1".into(),
        tree_hash: format!("t-{tag}"),
        touched_hash: hash_touched_paths(&[]),
    }
}

#[test]
fn check_cache_roundtrip_and_tamper_detection() {
    let dir = TempDir::new("parlamento-check-cache");
    let key = sample_key("alpha");
    let report = sample_report(true);

    store_check(&dir.0, key.clone(), report.clone()).unwrap();
    let hit = lookup_check(&dir.0, &key).expect("debe encontrar entrada válida");
    assert_eq!(hit.passed, 7);
    assert!(hit.ok);

    // Corromper contenido sin recalcular entry_hash invalida la línea.
    let file = dir.0.join(CHECK_CACHE_FILE);
    let raw = fs::read_to_string(&file).unwrap();
    let tampered = raw.replace("\"passed\":7", "\"passed\":99");
    fs::write(&file, tampered).unwrap();
    assert!(
        lookup_check(&dir.0, &key).is_none(),
        "una línea manipulada debe ser ignorada por verificación entry_hash"
    );
}

#[test]
fn check_cache_enforces_cap_500() {
    let dir = TempDir::new("parlamento-check-cap");
    for i in 0..(CHECK_CACHE_CAP + 5) {
        let key = sample_key(&format!("item-{i}"));
        store_check(&dir.0, key, sample_report(true)).unwrap();
    }
    assert!(lookup_check(&dir.0, &sample_key("item-0")).is_none());
    assert!(lookup_check(&dir.0, &sample_key("item-4")).is_none());
    assert!(lookup_check(&dir.0, &sample_key("item-5")).is_some());
    assert!(lookup_check(&dir.0, &sample_key(&format!("item-{}", CHECK_CACHE_CAP + 4))).is_some());
}

#[test]
fn receipt_cache_roundtrip_and_blocks_e_leak() {
    let dir = TempDir::new("parlamento-receipt-cache");
    let key = ReceiptCacheKey {
        chamber: "lower_house".into(),
        track: "fast_track".into(),
        committee: "tech".into(),
        artifact_hash: "a1".into(),
        context_hash: "c1".into(),
        skills_hash: "s1".into(),
    };
    let clean = CachedReceipt {
        key: key.clone(),
        verdict: "PASS".into(),
        summary: "Plan determinista aprobado".into(),
        findings: vec![],
        payload: serde_json::json!({"verdict": "PASS"}),
        positive_silence: false,
        guillotine_triggered: false,
    };
    store_receipt(&dir.0, clean).unwrap();
    let hit = lookup_receipt(&dir.0, &key).expect("recibo limpio debe persistirse");
    assert_eq!(hit.verdict, "PASS");

    let fake_email = format!("{}@{}", "persona", "gmail.com");
    let fake_token = format!("{}{}", "ghp_", "1234567890abcdef1234567890abcdef1234");
    let leaked = CachedReceipt {
        key: ReceiptCacheKey {
            context_hash: "c2".into(),
            ..key.clone()
        },
        verdict: "PASS".into(),
        summary: format!("Contacto privado: {fake_email}"),
        findings: vec![],
        payload: serde_json::json!({"token": fake_token}),
        positive_silence: false,
        guillotine_triggered: false,
    };
    let err = store_receipt(&dir.0, leaked).unwrap_err();
    assert!(
        err.starts_with("E_LEAK:"),
        "esperaba bloqueo E_LEAK, obtuve: {err}"
    );
}

#[test]
fn precedents_search_blocks_e_leak_and_enforces_cap_200() {
    let dir = TempDir::new("parlamento-precedents");

    let p1 = PrecedentEntry {
        date: "2026-12-09".into(),
        plan_slug: "016-open-evolution-mcp-caches".into(),
        plan_title: "Intelligence Caches deterministas y Skills over MCP".into(),
        track: "plenary_colosseum".into(),
        committee: "tech".into(),
        verdict: "PASS".into(),
        residual_risk_score: 9,
        requires_adr: true,
        adr_slug: Some("adr-0015".into()),
        summary: "Retira plugins y activa cache CAS JSONL con sha2".into(),
        accepted_tasks_count: 11,
        keywords: extract_keywords("intelligence caches cas jsonl skills mcp plugins"),
    };
    let p2 = PrecedentEntry {
        date: "2026-12-09".into(),
        plan_slug: "007-inquisitor-task-isolation".into(),
        plan_title: "Aislamiento por worktrees en Inquisitor".into(),
        track: "committee".into(),
        committee: "tech".into(),
        verdict: "PASS".into(),
        residual_risk_score: 6,
        requires_adr: false,
        adr_slug: None,
        summary: "Cada tarea corre en su propio worktree git".into(),
        accepted_tasks_count: 4,
        keywords: extract_keywords("worktrees inquisitor aislamiento git"),
    };
    store_precedent(&dir.0, p1).unwrap();
    store_precedent(&dir.0, p2).unwrap();

    let found = search_precedents(&dir.0, "como disenamos el cache cas jsonl", 2);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].plan_slug, "016-open-evolution-mcp-caches");

    let fake_secret = format!("{}{}", "ghp_", "abcdef1234567890abcdef1234567890abcd");
    let leaked = PrecedentEntry {
        date: "2026-12-09".into(),
        plan_slug: "leak-test".into(),
        plan_title: "Prueba con secreto".into(),
        track: "fast_track".into(),
        committee: "none".into(),
        verdict: "PASS".into(),
        residual_risk_score: 1,
        requires_adr: false,
        adr_slug: None,
        summary: format!("Llave filtrada {fake_secret}"),
        accepted_tasks_count: 1,
        keywords: vec![],
    };
    let err = store_precedent(&dir.0, leaked).unwrap_err();
    assert!(err.starts_with("E_LEAK:"), "got: {err}");

    let cap_dir = TempDir::new("parlamento-precedents-cap");
    for i in 0..(PRECEDENTS_CAP + 5) {
        let entry = PrecedentEntry {
            date: "2026-12-09".into(),
            plan_slug: format!("plan-{i:03}"),
            plan_title: format!("Plan numero {i}"),
            track: "fast_track".into(),
            committee: "none".into(),
            verdict: "PASS".into(),
            residual_risk_score: 2,
            requires_adr: false,
            adr_slug: None,
            summary: format!("Resumen limpio {i}"),
            accepted_tasks_count: 1,
            keywords: vec![format!("kw{i}")],
        };
        store_precedent(&cap_dir.0, entry).unwrap();
    }
    let all = list_precedents(&cap_dir.0);
    assert_eq!(all.len(), PRECEDENTS_CAP);
    assert_eq!(all.first().unwrap().plan_slug, "plan-005");
    assert_eq!(
        all.last().unwrap().plan_slug,
        format!("plan-{:03}", PRECEDENTS_CAP + 4)
    );
}

#[test]
#[cfg(feature = "core-fixtures")]
fn check_project_and_context_use_cas_and_ram_caches_on_repo() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();

    // Contexto semántico carga y guarda el grafo en caché RAM.
    let ctx = query_project_context(repo_root, &ContextQuery::default()).unwrap();
    assert!(!ctx.nodes.is_empty());
    assert!(graph_ram_cache_len() >= 1);

    // Primera llamada con una ruta única ejecuta WASM y guarda en check-cache.jsonl;
    // segunda llamada idéntica responde desde caché CAS (cached == true).
    let unique_touch = vec![format!("cache-probe-{}.md", std::process::id())];
    let first = check_project(repo_root, &unique_touch).unwrap();
    assert!(first.ok);
    assert!(!first.cached);

    let second = check_project(repo_root, &unique_touch).unwrap();
    assert!(second.ok);
    assert!(second.cached, "la segunda ejecución idéntica debe golpear check-cache.jsonl");
    assert_eq!(first.verdicts, second.verdicts);
}
