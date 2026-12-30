//! Acta (`parlamento prove`): el único comando de prueba para agentes.
//!
//! Corre los pasos de `.parlamento/prove.toml` en orden fijo, se detiene en el primer fallo y
//! responde con una línea. Cada paso verde queda sellado con la huella de sus entradas: si el
//! árbol no cambió, no se repite. Los pasos `per_package` (cargo) sellan cada miembro del
//! workspace por separado (Testigo) y solo vuelven a correr los que cambiaron y sus dependientes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::graph_ops;
use crate::interfaces::service;

pub const CONFIG_FILE: &str = ".parlamento/prove.toml";
const ACTA_DIR: &str = ".parlamento/acta";
const STATE_FILE: &str = "acta.json";
const MAX_FAILURES: usize = 5;
const MAX_LINE: usize = 220;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Rutas que ningún paso `per_package` lee: cambiarlas no reabre esos pasos.
    /// Una ruta que termina en `/` cubre su carpeta.
    #[serde(default)]
    pub inert: Vec<String>,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<Builtin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,
    /// Solo para `cargo`: añade `--workspace` o `-p <miembro>` por cada miembro sin sello.
    #[serde(default)]
    pub per_package: bool,
    /// `paquete/feature`: se pasan solo las de los miembros que corren.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// Si no está vacío, el sello depende solo de estas rutas (`dir/` cubre su carpeta),
    /// no de todo el árbol.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Builtin {
    Check,
    Guard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    Pass,
    Sealed,
    Fail,
    Pending,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepOutcome {
    pub name: String,
    pub status: StepStatus,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Acta {
    pub ok: bool,
    pub tree: String,
    pub steps: Vec<StepOutcome>,
    pub failures: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    pub elapsed_ms: u64,
    /// El veredicto completo que ve el agente.
    pub line: String,
}

/// Lo que ya pasó: `paso` o `paso:miembro` → clave de entradas.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    passed: BTreeMap<String, String>,
    summaries: BTreeMap<String, String>,
}

/// Miembro del workspace: nombre, carpeta relativa con `/` y dependencias dentro del workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub dir: String,
    pub deps: Vec<String>,
}

pub fn load_config(root: &Path) -> Result<Config, String> {
    let path = root.join(CONFIG_FILE);
    let raw = fs::read_to_string(&path)
        .map_err(|_| format!("E_ACTA: falta {CONFIG_FILE} en {}", root.display()))?;
    let config: Config =
        toml::from_str(&raw).map_err(|error| format!("E_ACTA: {CONFIG_FILE}: {error}"))?;
    let mut names = BTreeSet::new();
    for step in &config.steps {
        if !names.insert(step.name.as_str()) {
            return Err(format!("E_ACTA: paso repetido: {}", step.name));
        }
        if step.builtin.is_some() == !step.run.is_empty() {
            return Err(format!("E_ACTA: el paso {} necesita `builtin` o `run`, no ambos", step.name));
        }
        if step.per_package && step.run.first().map(String::as_str) != Some("cargo") {
            return Err(format!("E_ACTA: `per_package` solo vale con cargo ({})", step.name));
        }
        if step.per_package && !step.inputs.is_empty() {
            return Err(format!("E_ACTA: `inputs` no se combina con `per_package` ({})", step.name));
        }
    }
    Ok(config)
}

/// Primer directorio, desde `start` hacia arriba, con `.parlamento/prove.toml`.
pub fn find_root(start: &Path) -> Result<PathBuf, String> {
    let start = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    start
        .ancestors()
        .find(|dir| dir.join(CONFIG_FILE).is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("E_ACTA: falta {CONFIG_FILE} en {} o sus padres", start.display()))
}

/// Corre el acta del proyecto que contiene `start`. `force` ignora los sellos.
pub fn prove(start: &Path, force: bool) -> Result<Acta, String> {
    let started = Instant::now();
    let root = &find_root(start)?;
    let config = load_config(root)?;
    let acta_dir = root.join(ACTA_DIR);
    fs::create_dir_all(&acta_dir).map_err(|error| error.to_string())?;
    // Se ignora a sí misma: ni el estado ni los logs cambian la huella del árbol.
    fs::write(acta_dir.join(".gitignore"), "*\n").map_err(|error| error.to_string())?;
    let tree = parlamento_guard::git::full_tree_fingerprint(root)
        .map_err(|error| format!("E_ACTA: no pude leer el árbol con git: {error}"))?;
    let state_path = acta_dir.join(STATE_FILE);
    let mut state: State = fs::read_to_string(&state_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if force {
        state.passed.clear();
    }

    let needs_entries = config.steps.iter().any(|step| step.per_package || !step.inputs.is_empty());
    let entries = if needs_entries {
        parlamento_guard::git::tree_entries(root, &tree)?
    } else {
        Vec::new()
    };
    let package_keys = if config.steps.iter().any(|step| step.per_package) {
        let members = workspace_members(root)?;
        Some(effective_hashes(&members, &entries, &config.inert, &toolchain()))
    } else {
        None
    };

    let mut outcomes = Vec::new();
    let mut failures = Vec::new();
    let mut log = None;
    for step in &config.steps {
        if !failures.is_empty() {
            outcomes.push(StepOutcome {
                name: step.name.clone(),
                status: StepStatus::Pending,
                summary: "pendiente".into(),
            });
            continue;
        }
        let def = step_fingerprint(step);
        let result = match (&package_keys, step.per_package) {
            (Some(keys), true) => run_per_package(root, step, &def, keys, &mut state)?,
            _ => {
                let inputs = inputs_key(step, &tree, &entries);
                run_whole(root, step, &def, &inputs, &mut state)?
            }
        };
        if result.outcome.status == StepStatus::Fail {
            failures = result.failures;
            log = result.log;
        }
        outcomes.push(result.outcome);
    }

    // Si alguien editó mientras corría, lo probado no es `tree`: no se sella nada.
    let still = parlamento_guard::git::full_tree_fingerprint(root).ok().as_deref() == Some(tree.as_str());
    if still {
        save_state(&state_path, &state)?;
    }
    let ok = failures.is_empty();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let mut line = render(ok, &tree, &outcomes, &failures, log.as_deref(), elapsed_ms);
    if !still {
        line.push_str("\nel árbol cambió durante el acta: no se selló; vuelve a correr `parlamento prove`");
    }
    Ok(Acta { ok, tree, steps: outcomes, failures, log, elapsed_ms, line })
}

struct StepResult {
    outcome: StepOutcome,
    failures: Vec<String>,
    log: Option<String>,
}

fn run_whole(
    root: &Path,
    step: &Step,
    def: &str,
    inputs: &str,
    state: &mut State,
) -> Result<StepResult, String> {
    let key = sha_hex([def, inputs]);
    if state.passed.get(&step.name) == Some(&key) {
        return Ok(sealed(step, state));
    }
    let run = match step.builtin {
        Some(Builtin::Check) => run_check(root),
        Some(Builtin::Guard) => run_guard(root),
        None => run_command(root, step, &step.run)?,
    };
    if run.ok {
        state.passed.insert(step.name.clone(), key);
        state.summaries.insert(step.name.clone(), run.summary.clone());
    } else {
        state.passed.remove(&step.name);
    }
    Ok(finish(step, run))
}

fn run_per_package(
    root: &Path,
    step: &Step,
    def: &str,
    keys: &BTreeMap<String, String>,
    state: &mut State,
) -> Result<StepResult, String> {
    let stale: Vec<&String> = keys
        .iter()
        .filter(|(name, key)| {
            state.passed.get(&format!("{}:{name}", step.name)) != Some(&sha_hex([def, key]))
        })
        .map(|(name, _)| name)
        .collect();
    if stale.is_empty() {
        return Ok(sealed(step, state));
    }
    let all = stale.len() == keys.len();
    let selected: BTreeSet<&str> = stale.iter().map(|name| name.as_str()).collect();
    let args = package_args(&step.run, &step.features, &selected, all);
    let mut run = run_command(root, step, &args)?;
    for name in &stale {
        let slot = format!("{}:{name}", step.name);
        if run.ok {
            state.passed.insert(slot, sha_hex([def, &keys[*name]]));
        } else {
            state.passed.remove(&slot);
        }
    }
    if run.ok {
        if all {
            state.summaries.insert(step.name.clone(), run.summary.clone());
        } else {
            run.summary = format!(
                "{} ({}/{} sellados)",
                run.summary,
                keys.len() - stale.len(),
                keys.len()
            );
        }
    }
    Ok(finish(step, run))
}

fn sealed(step: &Step, state: &State) -> StepResult {
    let previous = state.summaries.get(&step.name).cloned().unwrap_or_else(|| "ok".into());
    StepResult {
        outcome: StepOutcome {
            name: step.name.clone(),
            status: StepStatus::Sealed,
            summary: format!("sellado ({previous})"),
        },
        failures: Vec::new(),
        log: None,
    }
}

fn finish(step: &Step, run: Run) -> StepResult {
    StepResult {
        outcome: StepOutcome {
            name: step.name.clone(),
            status: if run.ok { StepStatus::Pass } else { StepStatus::Fail },
            summary: if run.ok { run.summary } else { "FALLA".into() },
        },
        failures: run.failures,
        log: run.log,
    }
}

struct Run {
    ok: bool,
    summary: String,
    failures: Vec<String>,
    log: Option<String>,
}

fn run_check(root: &Path) -> Run {
    match graph_ops::check_project(root, &[]) {
        Ok(report) => Run {
            ok: report.ok,
            summary: format!("{}/{}", report.passed, report.passed + report.failed),
            failures: report
                .verdicts
                .iter()
                .filter(|verdict| verdict.status != "PASS")
                .map(|verdict| clip(&format!("{} ({}): {}", verdict.rule_id, verdict.adr_id, verdict.message)))
                .collect(),
            log: None,
        },
        Err(error) => Run { ok: false, summary: String::new(), failures: vec![clip(&error)], log: None },
    }
}

fn run_guard(root: &Path) -> Run {
    match service::guard_standalone(root, false) {
        Ok(output) => Run {
            ok: output.findings.is_empty(),
            summary: "0 hallazgos".into(),
            failures: output.findings.iter().map(|finding| clip(finding)).collect(),
            log: None,
        },
        Err(error) => Run { ok: false, summary: String::new(), failures: vec![clip(&error)], log: None },
    }
}

fn run_command(root: &Path, step: &Step, args: &[String]) -> Result<Run, String> {
    let (program, rest) = args.split_first().ok_or("E_ACTA: `run` vacío")?;
    let spawn = |program: &str| {
        Command::new(program)
            .args(rest)
            .current_dir(root)
            .env("CARGO_TERM_COLOR", "never")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .output()
    };
    // En Windows, `npm` y compañía son `.cmd`, que `Command` no resuelve solo.
    let output = match spawn(program) {
        Err(error) if cfg!(windows) && error.kind() == std::io::ErrorKind::NotFound => {
            spawn(&format!("{program}.cmd"))
        }
        other => other,
    };
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            return Ok(Run {
                ok: false,
                summary: String::new(),
                failures: vec![format!("no pude ejecutar `{program}`: {error}")],
                log: None,
            })
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log_rel = format!("{ACTA_DIR}/{}.log", step.name);
    fs::write(
        root.join(&log_rel),
        format!("$ {}\n{stdout}\n--- stderr ---\n{stderr}", args.join(" ")),
    )
    .map_err(|error| error.to_string())?;
    let ok = output.status.success();
    let is_cargo = program == "cargo";
    let summary = if is_cargo { cargo_summary(&stdout) } else { tap_summary(&stdout) };
    let failures = if ok {
        Vec::new()
    } else {
        let parsed = if is_cargo { cargo_failures(&stdout, &stderr) } else { tap_failures(&stdout) };
        if parsed.is_empty() {
            tail(&format!("{stdout}\n{stderr}"), 3)
        } else {
            parsed
        }
    };
    Ok(Run { ok, summary, failures, log: (!ok).then_some(log_rel) })
}

/// `run` con `--workspace` o `-p` por miembro, y solo las features de los miembros que corren.
pub fn package_args(
    run: &[String],
    features: &[String],
    selected: &BTreeSet<&str>,
    all: bool,
) -> Vec<String> {
    let mut extra = Vec::new();
    if all {
        extra.push("--workspace".to_string());
    } else {
        for name in selected {
            extra.extend(["-p".to_string(), name.to_string()]);
        }
    }
    let kept: Vec<&str> = features
        .iter()
        .map(String::as_str)
        .filter(|feature| all || feature.split('/').next().is_some_and(|pkg| selected.contains(pkg)))
        .collect();
    if !kept.is_empty() {
        extra.extend(["--features".to_string(), kept.join(",")]);
    }
    let split = run.iter().position(|arg| arg == "--").unwrap_or(run.len());
    let mut args = run[..split].to_vec();
    args.extend(extra);
    args.extend_from_slice(&run[split..]);
    args
}

fn workspace_members(root: &Path) -> Result<Vec<Member>, String> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("E_ACTA: cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "E_ACTA: cargo metadata: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let meta: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let workspace = meta["workspace_root"].as_str().unwrap_or_default();
    let packages = meta["packages"].as_array().cloned().unwrap_or_default();
    let names: BTreeSet<String> = packages
        .iter()
        .filter_map(|pkg| pkg["name"].as_str().map(String::from))
        .collect();
    Ok(packages
        .iter()
        .filter_map(|pkg| {
            let manifest = Path::new(pkg["manifest_path"].as_str()?);
            let dir = manifest.parent()?.strip_prefix(workspace).ok()?;
            let dir = dir.to_string_lossy().replace('\\', "/");
            let deps = pkg["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|dep| dep["name"].as_str())
                .filter(|dep| names.contains(*dep))
                .map(String::from)
                .collect();
            Some(Member { name: pkg["name"].as_str()?.to_string(), dir, deps })
        })
        .collect())
}

fn toolchain() -> String {
    Command::new("rustc")
        .arg("-V")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Clave por miembro: sus archivos, los de todo lo que alcanza en el workspace, lo compartido
/// (lo que no es de ningún miembro ni `inert`) y el toolchain. Sin anotar cada prueba.
pub fn effective_hashes(
    members: &[Member],
    entries: &[(String, String)],
    inert: &[String],
    toolchain: &str,
) -> BTreeMap<String, String> {
    let mut own: BTreeMap<&str, Sha256> =
        members.iter().map(|member| (member.name.as_str(), Sha256::new())).collect();
    let mut shared = Sha256::new();
    shared.update(toolchain.as_bytes());
    for (path, oid) in entries {
        let owner = members
            .iter()
            .filter(|member| member.dir.is_empty() || path == &member.dir || path.starts_with(&format!("{}/", member.dir)))
            .max_by_key(|member| member.dir.len());
        let hasher = match owner {
            Some(member) => own.get_mut(member.name.as_str()).expect("miembro conocido"),
            None if covers(path, inert) => continue,
            None => &mut shared,
        };
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(oid.as_bytes());
        hasher.update(b"\0");
    }
    let own: BTreeMap<&str, String> =
        own.into_iter().map(|(name, hasher)| (name, format!("{:x}", hasher.finalize()))).collect();
    let shared = format!("{:x}", shared.finalize());
    members
        .iter()
        .map(|member| {
            let mut reach = BTreeSet::new();
            let mut stack = vec![member.name.as_str()];
            while let Some(name) = stack.pop() {
                if reach.insert(name) {
                    if let Some(found) = members.iter().find(|m| m.name == name) {
                        stack.extend(found.deps.iter().map(String::as_str));
                    }
                }
            }
            let mut hasher = Sha256::new();
            hasher.update(shared.as_bytes());
            for name in reach {
                hasher.update(name.as_bytes());
                hasher.update(b"=");
                hasher.update(own.get(name).map(String::as_str).unwrap_or_default().as_bytes());
                hasher.update(b"\0");
            }
            (member.name.clone(), format!("{:x}", hasher.finalize()))
        })
        .collect()
}

/// Huella de lo que lee un paso: todo el árbol, o solo sus `inputs`.
fn inputs_key(step: &Step, tree: &str, entries: &[(String, String)]) -> String {
    if step.inputs.is_empty() {
        return tree.to_string();
    }
    let mut hasher = Sha256::new();
    for (path, oid) in entries.iter().filter(|(path, _)| covers(path, &step.inputs)) {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(oid.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

fn covers(path: &str, rules: &[String]) -> bool {
    rules.iter().any(|rule| match rule.strip_suffix('/') {
        Some(dir) => path.starts_with(&format!("{dir}/")),
        None => path == rule,
    })
}

fn step_fingerprint(step: &Step) -> String {
    serde_json::to_string(step).unwrap_or_default()
}

fn save_state(path: &Path, state: &State) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(state).map_err(|error| error.to_string())?;
    fs::write(path, raw).map_err(|error| error.to_string())
}

/// `N ok` de las líneas `test result:` de libtest; `ok` si no hay pruebas (clippy, check).
pub fn cargo_summary(stdout: &str) -> String {
    let (mut passed, mut ignored, mut seen) = (0u64, 0u64, false);
    for line in stdout.lines().filter(|line| line.starts_with("test result:")) {
        seen = true;
        passed += count_before(line, "passed");
        ignored += count_before(line, "ignored");
    }
    match (seen, ignored) {
        (false, _) => "ok".into(),
        (true, 0) => format!("{passed} ok"),
        (true, _) => format!("{passed} ok, {ignored} ign"),
    }
}

/// Una línea por prueba rota o error de compilación: `nombre · archivo:línea · mensaje`.
pub fn cargo_failures(stdout: &str, stderr: &str) -> Vec<String> {
    let mut found = Vec::new();
    let lines: Vec<&str> = stdout.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let name = line
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----").or_else(|| rest.strip_suffix(" stderr ----")));
        let Some(name) = name else {
            index += 1;
            continue;
        };
        index += 1;
        let mut location = String::new();
        let mut message = Vec::new();
        while index < lines.len() && !lines[index].starts_with("---- ") && lines[index] != "failures:" {
            let current = lines[index].trim();
            if let Some((_, at)) = current.split_once("panicked at ") {
                location = at.trim_end_matches(':').to_string();
            } else if !location.is_empty() && !current.is_empty() && !current.starts_with("note:") && message.len() < 3 {
                message.push(current);
            }
            index += 1;
        }
        let mut parts = vec![name.to_string()];
        if !location.is_empty() {
            parts.push(location);
        }
        if !message.is_empty() {
            parts.push(message.join(" · "));
        }
        found.push(clip(&parts.join(" · ")));
    }
    for line in stdout.lines() {
        if let Some(name) = line.strip_prefix("test ").and_then(|rest| rest.strip_suffix(" ... FAILED")) {
            if !found.iter().any(|entry| entry.starts_with(name)) {
                found.push(clip(name));
            }
        }
    }
    let lines: Vec<&str> = stderr.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let is_error = line.starts_with("error[")
            || (line.starts_with("error: ")
                && !line.starts_with("error: test failed")
                && !line.starts_with("error: could not compile")
                && !line.contains(" target failed")
                && !line.contains(" targets failed"));
        if !is_error {
            continue;
        }
        let location = lines[index + 1..]
            .iter()
            .take(4)
            .find_map(|next| next.trim_start().strip_prefix("--> "));
        found.push(clip(&match location {
            Some(at) => format!("{} · {at}", line.trim()),
            None => line.trim().to_string(),
        }));
    }
    found
}

/// `N ok` desde los totales TAP de `node --test`.
pub fn tap_summary(stdout: &str) -> String {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("# pass "))
        .map(|count| format!("{} ok", count.trim()))
        .unwrap_or_else(|| "ok".into())
}

/// Pruebas `not ok` del TAP, sin las suites que solo las agrupan.
pub fn tap_failures(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("not ok "))
        .filter_map(|rest| rest.split_once(" - ").map(|(_, name)| clip(name)))
        .collect()
}

fn count_before(line: &str, label: &str) -> u64 {
    line.split(';')
        .find_map(|part| part.trim().strip_suffix(label))
        .and_then(|count| count.trim().rsplit(' ').next())
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

fn tail(text: &str, max: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    lines[lines.len().saturating_sub(max)..].iter().map(|line| clip(line)).collect()
}

fn clip(text: &str) -> String {
    let flat = text.replace('\n', " · ");
    match flat.char_indices().nth(MAX_LINE) {
        Some((cut, _)) => format!("{}…", &flat[..cut]),
        None => flat,
    }
}

fn render(
    ok: bool,
    tree: &str,
    steps: &[StepOutcome],
    failures: &[String],
    log: Option<&str>,
    elapsed_ms: u64,
) -> String {
    let mut head = vec![format!("{} acta {}", if ok { "PASS" } else { "FAIL" }, &tree[..tree.len().min(8)])];
    head.extend(steps.iter().map(|step| format!("{} {}", step.name, step.summary)));
    if steps.iter().all(|step| step.status == StepStatus::Sealed) {
        head.push("nada cambió".into());
    }
    head.push(duration(elapsed_ms));
    let mut out = head.join(" · ");
    for failure in failures.iter().take(MAX_FAILURES) {
        out.push_str(&format!("\n- {failure}"));
    }
    if failures.len() > MAX_FAILURES {
        out.push_str(&format!("\n- +{} más", failures.len() - MAX_FAILURES));
    }
    if let Some(log) = log {
        out.push_str(&format!("\nlog: {log}"));
    }
    out
}

fn duration(ms: u64) -> String {
    match ms {
        0..=999 => format!("{:.1}s", ms as f64 / 1000.0),
        1000..=59_999 => format!("{}s", ms / 1000),
        _ => format!("{}m{:02}s", ms / 60_000, (ms / 1000) % 60),
    }
}

fn sha_hex<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}
