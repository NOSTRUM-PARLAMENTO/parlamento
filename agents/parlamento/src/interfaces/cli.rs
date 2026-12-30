use std::fs;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::OnceLock;

use crate::core::chambers::{Committee, Track};
use crate::core::evals::{TrackFit, UsedModel, UserFeedback};
use crate::engine::{acta, graph_ops};
use crate::interfaces::{agentic, cervantes, darwin, mcp};
use crate::interfaces::service::{
    self, build_feedback, close_session, guard_session, guard_standalone, load_session,
    parse_track_fit, prepare, promulgate_session, session_status, today_utc_date, GuardOutput,
    StartOptions,
};
use crate::workspace::{catalog, census, gate};
use crate::workspace::project::Session;

pub fn run() -> i32 {
    if let Ok(cwd) = std::env::var("INIT_CWD") {
        let _ = std::env::set_current_dir(cwd);
    }
    match execute() {
        Ok(code) => code,
        Err(message) => {
            let (fault, exit) = agentic::fault(&message);
            eprintln!("{fault}");
            exit
        }
    }
}

/// `--budget N`: tope de tokens de la salida JSON, para todo el comando.
static BUDGET: OnceLock<usize> = OnceLock::new();

/// Salida JSON: legible sin presupuesto; compacta y plegada con `--budget`.
fn print_json(value: &impl serde::Serialize) -> Result<(), String> {
    let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
    match BUDGET.get() {
        Some(budget) => println!("{}", agentic::fold(&value, *budget)?),
        None => println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?
        ),
    }
    Ok(())
}

fn take_budget(args: &mut Vec<String>) -> Result<(), String> {
    let Some(index) = args.iter().position(|arg| arg == "--budget") else {
        return Ok(());
    };
    let raw = args
        .get(index + 1)
        .ok_or("E_USAGE: falta el número tras --budget")?;
    let budget = raw
        .parse::<usize>()
        .map_err(|_| format!("E_USAGE: --budget espera un entero, recibido: {raw}"))?;
    args.drain(index..=index + 1);
    let _ = BUDGET.set(budget);
    Ok(())
}

fn execute() -> Result<i32, String> {
    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    take_budget(&mut args)?;
    let publish = args.iter().any(|arg| arg == "--publish");
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let command = args.first().cloned().unwrap_or_default();

    if command.is_empty() || command == "manifest" {
        let manifest = agentic::manifest(&mcp::tool_definitions());
        match BUDGET.get() {
            Some(_) => print_json(
                &serde_json::from_str::<serde_json::Value>(&manifest).map_err(|e| e.to_string())?,
            )?,
            None => println!("{manifest}"),
        }
        return Ok(0);
    }

    if command == "--help" || command == "help" {
        print_help();
        return Ok(0);
    }

    if command == "gate" {
        return run_gate(&args[1..]);
    }

    if command == "expand" {
        let reference = args.get(1).ok_or("E_USAGE: parlamento expand @<vista>#/puntero")?;
        print_json(&agentic::expand(reference)?)?;
        return Ok(0);
    }

    if command == "floor" {
        return run_floor(&args[1..]);
    }

    if command == "watch" {
        return run_watch(&args[1..]);
    }

    if command == "mcp" {
        return mcp::run_stdio();
    }

    if command == "darwin" {
        return run_darwin(&args[1..]);
    }

    if command == "install" {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let repo = catalog::find_repo(&cwd)?;
        let destination = repo.join("agents").join("parlamento").join(".skills");
        let report = catalog::install(&repo, &destination)?;
        print_json(&report)?;
        return Ok(0);
    }

    if command == "start" {
        return run_start(&args[1..]);
    }

    if command == "guard" {
        let scan_path = args
            .get(1)
            .filter(|arg| !arg.starts_with("--"))
            .map(String::as_str);
        return run_guard(scan_path, publish);
    }

    if command == "session" {
        return run_session(&args[1..], publish, dry_run);
    }

    if command == "evals" {
        return run_evals(&args[1..]);
    }

    if command == "adr" {
        return run_adr(&args[1..]);
    }

    if command == "telemetry" {
        return run_telemetry(&args[1..]);
    }

    if command == "census" || command == "censo" {
        return run_census(&args[1..]);
    }

    if command == "lesson" {
        return run_lesson(&args[1..]);
    }

    if command == "rules" {
        return run_rules(&args[1..]);
    }

    if command == "check" {
        return run_check(&args[1..]);
    }

    if command == "prove" {
        return run_prove(&args[1..]);
    }

    if command == "init" {
        return run_init(&args[1..]);
    }

    if command == "cervantes" {
        return run_cervantes(&args[1..]);
    }

    if command == "verify-receipt" {
        let path = args.get(1).ok_or("Uso: parlamento verify-receipt <decree.receipt.json>")?;
        let key = std::env::var(crate::output::receipt::RECEIPT_KEY_ENV).ok();
        let verified = crate::output::receipt::verify(
            std::path::Path::new(path),
            key.as_deref().map(str::as_bytes),
        )?;
        print_json(&verified)?;
        return Ok(0);
    }

    if command == "export" {
        return run_export_cmd(&args[1..], dry_run);
    }

    Err("Comando desconocido. Ejecuta `parlamento --help`.".into())
}

fn print_help() {
    println!(
        "{}\n\
Sin argumentos, `parlamento` imprime el manifiesto JSON para agentes. Esta ayuda es para humanos.\n\n\
parlamento mcp\n\
parlamento start <proyecto> \"<petición>\" [--fast-track|--urgent|--plenary|--committee tech|strategy|ui|writing] [--high-risk] [--irreversible] [--seat <rol|all>=<harness>:<modelo>[:<familia>]]\n\
parlamento install\n\
parlamento guard <directorio> [--publish]\n\
parlamento session <carpeta> grill [--objetivo \"..\"] [--intocable \"..\"] [--libre \"..\"] [--vara \"..\"] [--entrega \"..\"] [--skip \"<motivo>\"]\n\
parlamento session <carpeta> prepare <cámara> [skills...]\n\
parlamento session <carpeta> accept <cámara> <respuesta.txt> [--used-harness <h>] [--used-model <m>] [--used-family <f>] [--used-tokens <n>]\n\
parlamento session <carpeta> guard [--publish]\n\
parlamento session <carpeta> status\n\
parlamento session <carpeta> promulgate [proyecto] [--date YYYY-MM-DD] [--dry-run] [--option <id>] [--rating 1-5] [--track-fit too_light|right|too_heavy] [--feedback \"<nota>\"]\n\
parlamento session <carpeta> close [--rating 1-5] [--track-fit too_light|right|too_heavy] [--feedback \"<nota>\"]\n\
parlamento darwin <genesis|propose|plan|evaluate|select|express|guard|promote|fossils> ['<json>']
parlamento adr <migrate|render <id>> [proyecto]
parlamento rules build [proyecto]
parlamento init --graph [proyecto]
parlamento check [proyecto] [--paths a,b]
parlamento prove [proyecto] [--force] [--json]   (el único comando de prueba: una línea)
parlamento cervantes <check <archivo|--commit-msg <msg>>|hook|rewrite <archivo> [--backend claude|cursor] [--apply]|install-hooks [--bin <ruta>] [--dry-run]>
parlamento evals report [--project <ruta|hash>] [--file <ruta-evals.jsonl>]
parlamento telemetry <status|on|off|show|export|purge>
parlamento census [status|scan|adopt|show|decline|reset] [--code <código>] [--json]
parlamento census seat <rol|colosseum|all> <harness> <modelo> [--family <familia>]
parlamento census unseat <rol|colosseum|all>
parlamento gate [list|deny <id>]   (solo el humano, en su terminal)
parlamento floor <carpeta> [--follow] [--seat <cámara>]
parlamento watch <carpeta> [--once]
parlamento expand @<vista>#/puntero
parlamento [cualquier comando] --budget <tokens>
parlamento verify-receipt <carpeta-de-sesión>/decree.receipt.json
parlamento export <repo> --out <dir> [--dry-run] [--receipt <ruta>] [--manifest <ruta>]",
        agentic::HELLO
    );
}

fn run_export_cmd(args: &[String], dry_run: bool) -> Result<i32, String> {
    let target_repo = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .ok_or("Uso: parlamento export <repo> --out <dir> [--dry-run] [--receipt <ruta>]")?;
    let mut out_dir: Option<std::path::PathBuf> = None;
    let mut receipt_path: Option<std::path::PathBuf> = None;
    let mut manifest_path: Option<std::path::PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                out_dir = args.get(i + 1).map(std::path::PathBuf::from);
                i += 2;
            }
            "--receipt" => {
                receipt_path = args.get(i + 1).map(std::path::PathBuf::from);
                i += 2;
            }
            "--manifest" => {
                manifest_path = args.get(i + 1).map(std::path::PathBuf::from);
                i += 2;
            }
            "--dry-run" => {
                i += 1;
            }
            other => return Err(format!("Flag desconocido en export: {other}")),
        }
    }
    let out_dir = out_dir.ok_or("Falta --out <dir> en `parlamento export`.")?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let repo_root = catalog::find_repo(&cwd).unwrap_or(cwd);
    let report = crate::output::export::run_export(&crate::output::export::ExportOptions {
        repo_root,
        target_repo,
        out_dir,
        dry_run,
        receipt_path,
        manifest_path,
    })?;
    print_json(&report)?;
    Ok(0)
}

fn run_darwin(args: &[String]) -> Result<i32, String> {
    let op = args.first().cloned().unwrap_or_default();
    let mut input: serde_json::Value = match args.get(1) {
        Some(raw) => serde_json::from_str(raw).map_err(|error| error.to_string())?,
        None => serde_json::json!({}),
    };
    let Some(fields) = input.as_object_mut() else {
        return Err("darwin espera un objeto JSON".into());
    };
    fields.insert("op".into(), serde_json::Value::String(op));
    let (out, code) = match darwin::dispatch(&input) {
        Ok(value) => (value, 0),
        Err(fault) => (fault.to_json(), 2),
    };
    println!("{out}");
    Ok(code)
}

fn run_lesson(args: &[String]) -> Result<i32, String> {
    use darwin_core::lessons::{now_epoch_secs, LessonStatus, LessonStore, SignatureKind, LESSONS_ENV};

    let sub = args
        .first()
        .map(String::as_str)
        .ok_or("Uso: parlamento lesson <add|list|confirm|dismiss|purge> ...")?;
    let store = LessonStore::open_from_env()
        .map_err(|f| f.to_json().to_string())?
        .ok_or_else(|| format!("Configura {LESSONS_ENV} apuntando a un archivo JSONL fuera de Git."))?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;

    let value = match sub {
        "list" => serde_json::to_value(store.list().map_err(|f| f.to_json().to_string())?),
        "add" => {
            let kind_raw = args
                .get(1)
                .ok_or("Uso: parlamento lesson add <path_glob|topic|command|error_regex> <pattern> <remedy>")?;
            let pattern = args
                .get(2)
                .ok_or("Uso: parlamento lesson add <kind> <pattern> <remedy>")?;
            let remedy = args
                .get(3)
                .ok_or("Uso: parlamento lesson add <kind> <pattern> <remedy>")?;
            let kind = match kind_raw.as_str() {
                "path_glob" => SignatureKind::PathGlob,
                "topic" => SignatureKind::Topic,
                "command" => SignatureKind::Command,
                "error_regex" => SignatureKind::ErrorRegex,
                _ => return Err(format!("Tipo de firma invalido: {kind_raw}")),
            };
            let lesson = store
                .add(&cwd, LessonStatus::Active, kind, pattern, remedy, now_epoch_secs())
                .map_err(|f| f.to_json().to_string())?;
            serde_json::to_value(lesson)
        }
        "confirm" => {
            let id = args.get(1).ok_or("Uso: parlamento lesson confirm <id>")?;
            serde_json::to_value(store.confirm(id).map_err(|f| f.to_json().to_string())?)
        }
        "dismiss" => {
            let id = args.get(1).ok_or("Uso: parlamento lesson dismiss <id>")?;
            serde_json::to_value(store.dismiss(id).map_err(|f| f.to_json().to_string())?)
        }
        "purge" => serde_json::to_value(
            store
                .purge(now_epoch_secs())
                .map_err(|f| f.to_json().to_string())?,
        ),
        _ => return Err(format!("Subcomando desconocido en lesson: {sub}")),
    }
    .map_err(|e| e.to_string())?;
    print_json(&value)?;
    Ok(0)
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Pregunta en la terminal. Sin terminal (o sin respuesta afirmativa) es un no: nunca se asume
/// permiso.
fn ask_permission(question: &str) -> bool {
    use std::io::{BufRead, Write};
    if !interactive() {
        return false;
    }
    eprint!("{question} [s/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "s" | "si" | "sí" | "y" | "yes")
}

fn print_notice() {
    let notice = census::notice();
    eprintln!("El censo inspecciona esta máquina:");
    for key in ["reads", "never"] {
        for line in notice[key].as_array().into_iter().flatten() {
            eprintln!("  - {}", line.as_str().unwrap_or_default());
        }
    }
    eprintln!("  - escribe {}", notice["writes"].as_str().unwrap_or_default());
}

/// Permiso para una operación del censo: el humano en su terminal o, sin terminal, un código de
/// `parlamento gate`. Sin ninguno de los dos devuelve E_CONSENT y no se toca nada.
fn census_permission(op: &str, question: &str, code: Option<&str>) -> Result<(), String> {
    if code.is_none() && interactive() {
        return if ask_permission(question) {
            Ok(())
        } else {
            Err(format!("E_CONSENT: el humano no autorizó `{op}`."))
        };
    }
    gate::check(op, code, census::notice())
}

fn run_census(args: &[String]) -> Result<i32, String> {
    let as_json = args.iter().any(|arg| arg == "--json");
    let mut family = None;
    let mut code = None;
    let mut positionals = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {}
            "--yes" | "-y" => {
                return Err("E_CONSENT: --yes ya no existe; el permiso lo da el humano en su terminal o con `parlamento gate`.".into());
            }
            "--family" => {
                index += 1;
                family = Some(args.get(index).ok_or("Falta la familia tras --family")?.clone());
            }
            "--code" => {
                index += 1;
                code = Some(args.get(index).ok_or("Falta el código tras --code")?.clone());
            }
            flag if flag.starts_with("--") => {
                return Err(format!("Opción desconocida en census: {flag}"));
            }
            value => positionals.push(value),
        }
        index += 1;
    }
    let dir = census::census_dir()?;
    let show = |value: serde_json::Value| -> Result<i32, String> {
        let profile = census::load(&dir)?;
        match (as_json, profile) {
            (false, Some(profile)) => println!("{}", census::render(&profile)),
            _ => print_json(&value)?,
        }
        Ok(0)
    };
    let code = code.as_deref();
    match positionals.first().copied().unwrap_or("status") {
        "status" => show(census::status(&dir)?),
        "show" => {
            print_json(&census::status(&dir)?)?;
            Ok(0)
        }
        "scan" => {
            if code.is_none() && interactive() {
                print_notice();
            }
            census_permission("census.scan", "¿Autorizas el censo de harnesses, modelos y equipo?", code)?;
            census::scan(&dir, true, &[])?;
            show(census::status(&dir)?)?;
            if census::load(&dir)?.as_ref().is_some_and(census::proposal_is_adopted) {
                eprintln!("La investidura propuesta ya es la vigente: no hay nada que adoptar.");
                Ok(0)
            } else if interactive() && ask_permission("¿Adoptas esta investidura para las cámaras y logic-colosseum?") {
                show(census::adopt(&dir, true)?)
            } else {
                eprintln!("Propuesta guardada sin adoptar: `parlamento census adopt` cuando quieras.");
                Ok(0)
            }
        }
        "adopt" => {
            census_permission("census.adopt", "¿Adoptas la investidura propuesta?", code)?;
            show(census::adopt(&dir, true)?)
        }
        "seat" => {
            let (Some(role), Some(harness), true) =
                (positionals.get(1), positionals.get(2), positionals.len() > 3)
            else {
                return Err("Uso: parlamento census seat <rol|colosseum|all> <harness> <modelo> [--family <familia>]".into());
            };
            let request = census::SeatRequest {
                harness: (*harness).to_string(),
                model: positionals[3..].join(" "),
                family: family.clone(),
            };
            show(census::pin(&dir, role, &request)?)
        }
        "unseat" => {
            let role = positionals.get(1).ok_or("Uso: parlamento census unseat <rol|colosseum|all>")?;
            show(census::unpin(&dir, role)?)
        }
        "decline" => show(census::decline(&dir)?),
        "reset" => {
            census_permission("census.reset", "¿Borras el censo y los asientos fijados?", code)?;
            show(census::reset(&dir, true)?)
        }
        other => Err(format!(
            "Subcomando de census desconocido: {other}. Usa status|scan|adopt|seat|unseat|show|decline|reset."
        )),
    }
}

fn run_telemetry(args: &[String]) -> Result<i32, String> {
    use crate::workspace::telemetry;
    let dir = telemetry::telemetry_dir()?;
    let text = match args.first().map(String::as_str).unwrap_or("status") {
        "status" => telemetry::status(&dir),
        "on" => telemetry::set_enabled(&dir, true)?,
        "off" => telemetry::set_enabled(&dir, false)?,
        "show" => telemetry::show(&dir)?,
        "export" => telemetry::export(&dir)?,
        "purge" => telemetry::purge(&dir)?,
        _ => return Err("Uso: parlamento telemetry <status|on|off|show|export|purge>".into()),
    };
    println!("{text}");
    Ok(0)
}

fn run_adr(args: &[String]) -> Result<i32, String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    match sub {
        "migrate" => {
            let project = args.get(1).map(Path::new).unwrap_or(&cwd);
            let report = graph_ops::migrate_project_adrs(project)?;
            print_json(&report)?;
            Ok(0)
        }
        "render" => {
            let id = args
                .get(1)
                .ok_or_else(|| "Uso: parlamento adr render <ADR-NNNN> [proyecto]".to_string())?;
            let project = args.get(2).map(Path::new).unwrap_or(&cwd);
            let md = graph_ops::render_adr(project, id)?;
            print!("{md}");
            Ok(0)
        }
        _ => Err("Uso: parlamento adr <migrate|render <id>> [proyecto]".into()),
    }
}

fn run_rules(args: &[String]) -> Result<i32, String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    if sub != "build" {
        return Err("Uso: parlamento rules build [proyecto]".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let project = args.get(1).map(Path::new).unwrap_or(&cwd);
    let report = graph_ops::build_rules(project)?;
    print_json(&report)?;
    Ok(0)
}

fn run_init(args: &[String]) -> Result<i32, String> {
    if !args.iter().any(|arg| arg == "--graph") {
        return Err("Uso: parlamento init --graph [proyecto]".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let project = args
        .iter()
        .find(|arg| !arg.starts_with("--"))
        .map(Path::new)
        .unwrap_or(&cwd);
    let report = graph_ops::init_graph(project)?;
    print_json(&report)?;
    Ok(0)
}

fn run_check(args: &[String]) -> Result<i32, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut project_path: Option<&Path> = None;
    let mut paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--paths" {
            if let Some(raw) = args.get(i + 1) {
                paths.extend(
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from),
                );
                i += 2;
                continue;
            }
        } else if !args[i].starts_with("--") && project_path.is_none() {
            project_path = Some(Path::new(&args[i]));
        }
        i += 1;
    }
    let project = project_path.unwrap_or(&cwd);
    let report = graph_ops::check_project(project, &paths)?;
    if report.ok {
        println!(
            "PASS parlamento check · {}/{} reglas · wasm {}",
            report.passed,
            report.passed + report.failed,
            &report.wasm_hash[..report.wasm_hash.len().min(12)]
        );
        Ok(0)
    } else {
        println!(
            "FAIL parlamento check · {}/{} reglas fallidas",
            report.failed,
            report.passed + report.failed
        );
        for v in report.verdicts.iter().filter(|v| v.status != "PASS") {
            eprintln!("  [{}] {} ({}): {}", v.status, v.rule_id, v.adr_id, v.message);
        }
        Ok(1)
    }
}

fn run_prove(args: &[String]) -> Result<i32, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut project: Option<&Path> = None;
    let (mut force, mut as_json) = (false, false);
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            "--json" => as_json = true,
            other if !other.starts_with("--") && project.is_none() => project = Some(Path::new(other)),
            other => return Err(format!("E_USAGE: opción desconocida en prove: {other}")),
        }
    }
    let acta = acta::prove(project.unwrap_or(&cwd), force)?;
    if as_json {
        print_json(&acta)?;
    } else {
        println!("{}", acta.line);
    }
    Ok(if acta.ok { 0 } else { 1 })
}

fn run_start(args: &[String]) -> Result<i32, String> {
    let mut positionals = Vec::new();
    let mut explicit_track: Option<Track> = None;
    let mut committee = Committee::None;
    let mut high_risk = false;
    let mut reversible = true;
    let mut urgent = false;
    let mut seats = Vec::new();

    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--seat" => {
                index += 1;
                let raw = args
                    .get(index)
                    .ok_or("Falta <rol>=<harness>:<modelo> tras --seat")?;
                let (role, seat) = raw
                    .split_once('=')
                    .ok_or_else(|| format!("Asiento inválido `{raw}`: usa <rol>=<harness>:<modelo>"))?;
                seats.push((role.trim().to_string(), census::SeatRequest::parse(seat)?));
            }
            "--fast-track" => explicit_track = Some(Track::FastTrack),
            "--urgent" => urgent = true,
            "--plenary" | "--colosseum" => explicit_track = Some(Track::PlenaryColosseum),
            "--high-risk" => high_risk = true,
            "--irreversible" => reversible = false,
            "--committee" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "Falta el nombre de la comisión tras --committee".to_string())?;
                committee = Committee::parse(value)
                    .ok_or_else(|| format!("Comisión desconocida: {value}"))?;
            }
            arg if arg.starts_with("--") => {
                return Err(format!("Opción desconocida en start: {arg}"));
            }
            arg => positionals.push(arg),
        }
        index += 1;
    }

    let (Some(project), Some(prompt)) = (positionals.first(), positionals.get(1)) else {
        return Err(
            "Uso: parlamento start <proyecto> \"<petición>\" [--fast-track|--urgent|--plenary|--committee tech|strategy|ui|writing] [--high-risk] [--irreversible]"
                .into(),
        );
    };

    let mut session = service::start(StartOptions {
        project: (*project).to_string(),
        prompt: (*prompt).to_string(),
        explicit_track,
        committee,
        high_risk,
        reversible,
        urgent,
        runs_dir: None,
    })?;
    let warnings = service::seat_session(&mut session, &seats)?;
    for warning in &warnings {
        eprintln!("Aviso de asientos: {warning}");
    }
    if let Some(hint) = census::start_note().get("hint").and_then(serde_json::Value::as_str) {
        eprintln!("Censo: {hint} CLI: `parlamento census scan`.");
    }
    print_json(&session)?;
    Ok(0)
}

fn run_session(args: &[String], publish: bool, dry_run: bool) -> Result<i32, String> {
    let Some(folder) = args.first() else {
        return Err("Falta la carpeta de sesión.".into());
    };
    let Some(subcommand) = args.get(1).map(String::as_str) else {
        return Err(
            "Falta el subcomando de sesión: prepare|accept|guard|status|promulgate|close".into(),
        );
    };
    let mut session = load_session(Path::new(folder))?;
    let rest = &args[2..];

    match subcommand {
        "guard" => {
            if publish || rest.iter().any(|arg| !arg.starts_with("--")) {
                return Err(service::SESSION_SCAN_ERROR.into());
            }
            run_guard_session(&mut session)
        }
        "status" => {
            let current = session_status(&session)?;
            print_json(&agentic::with_moves(&session, &current, &current))?;
            Ok(0)
        }
        "grill" => run_grill(&mut session, rest),
        "prepare" => run_prepare(&session, rest),
        "accept" => run_accept(&mut session, rest),
        "promulgate" => run_promulgate(&mut session, rest, dry_run),
        "close" | "abort" => run_close(&mut session, rest),
        other => Err(format!("Subcomando de sesión desconocido: {other}")),
    }
}

fn run_grill(session: &mut Session, args: &[String]) -> Result<i32, String> {
    let mut answers = std::collections::BTreeMap::new();
    let mut skip = None;
    let mut pairs = args.iter();
    while let Some(flag) = pairs.next() {
        let value = pairs.next().ok_or_else(|| format!("{flag} necesita un valor"))?;
        match flag.strip_prefix("--") {
            Some("skip") => skip = Some(value.clone()),
            Some(part) => {
                answers.insert(part.to_string(), value.clone());
            }
            None => return Err(format!("Argumento inesperado: {flag}")),
        }
    }
    let output = service::grill(session, &answers, skip.as_deref())?;
    print_json(&output)?;
    Ok(0)
}

fn run_prepare(session: &Session, args: &[String]) -> Result<i32, String> {
    let chamber_name = args.first().ok_or_else(|| {
        "Uso: parlamento session <carpeta> prepare <cámara> [skills...]".to_string()
    })?;
    let skill_names = args
        .iter()
        .skip(1)
        .filter(|arg| !arg.starts_with("--") && arg.as_str() != "-")
        .cloned()
        .collect::<Vec<_>>();
    let output = prepare(session, chamber_name, &skill_names)?;
    print_json(&output)?;
    Ok(0)
}

fn run_accept(session: &mut Session, args: &[String]) -> Result<i32, String> {
    let (Some(chamber_name), Some(response_path)) = (args.first(), args.get(1)) else {
        return Err("Uso: parlamento session <carpeta> accept <cámara> <respuesta.txt>".into());
    };
    let (mut harness, mut model, mut family, mut tokens) = (None, None, None, None);
    let mut options = args[2..].iter();
    while let Some(flag) = options.next() {
        let value = options
            .next()
            .ok_or_else(|| format!("Falta el valor tras {flag}"))?;
        let slot = match flag.as_str() {
            "--used-harness" => &mut harness,
            "--used-model" => &mut model,
            "--used-family" => &mut family,
            "--used-tokens" => {
                tokens = Some(value.parse::<u64>().map_err(|_| {
                    format!("--used-tokens espera un entero no negativo, recibido: {value}")
                })?);
                continue;
            }
            other => return Err(format!("Opción desconocida en accept: {other}")),
        };
        *slot = Some(value.as_str());
    }
    let used = UsedModel::declared(harness, model, family, tokens)?;
    let raw = fs::read_to_string(response_path).map_err(|error| error.to_string())?;
    let next = service::accept_raw(session, chamber_name, &raw, used)?;
    print_json(&agentic::with_moves(session, &next, &next))?;
    Ok(0)
}

fn run_guard_session(session: &mut Session) -> Result<i32, String> {
    let output = guard_session(session)?;
    print_json(&agentic::with_moves(session, &output.status, &output))?;
    Ok(if output.findings.is_empty() { 0 } else { 4 })
}

fn run_guard(scan_path: Option<&str>, publish: bool) -> Result<i32, String> {
    let Some(scan_path) = scan_path else {
        return Err("Uso: parlamento guard <directorio> [--publish]".into());
    };
    print_guard(&guard_standalone(Path::new(scan_path), publish)?)
}

fn print_guard(output: &GuardOutput) -> Result<i32, String> {
    print_json(output)?;
    Ok(if output.findings.is_empty() { 0 } else { 4 })
}

/// Feedback flags shared by `promulgate` and `close`.
#[derive(Default)]
struct FeedbackArgs {
    rating: Option<u8>,
    track_fit: Option<TrackFit>,
    note: Option<String>,
}

impl FeedbackArgs {
    /// Consumes the flag at `index` and its value. Returns false when the flag is not its own.
    fn take(&mut self, args: &[String], index: &mut usize) -> Result<bool, String> {
        let flag = args[*index].as_str();
        let missing = match flag {
            "--rating" => "Falta un número (1-5) tras --rating",
            "--track-fit" => "Falta valor tras --track-fit",
            "--feedback" => "Falta la nota tras --feedback",
            _ => return Ok(false),
        };
        *index += 1;
        let raw = args.get(*index).ok_or_else(|| missing.to_string())?;
        match flag {
            "--rating" => {
                let value = raw
                    .parse::<u8>()
                    .map_err(|_| format!("Valor inválido para --rating: {raw}"))?;
                self.rating = Some(value);
            }
            "--track-fit" => self.track_fit = Some(parse_track_fit(raw)?),
            _ => self.note = Some(raw.clone()),
        }
        Ok(true)
    }

    fn build(self) -> Result<Option<UserFeedback>, String> {
        build_feedback(self.rating, self.track_fit, self.note)
    }
}

fn run_promulgate(session: &mut Session, args: &[String], dry_run: bool) -> Result<i32, String> {
    let mut target_dir: Option<String> = None;
    let mut date = today_utc_date();
    let mut chosen_option: Option<String> = None;
    let mut feedback = FeedbackArgs::default();
    let mut index = 0usize;
    while index < args.len() {
        if feedback.take(args, &mut index)? {
            index += 1;
            continue;
        }
        match args[index].as_str() {
            "--dry-run" => {}
            "--option" => {
                index += 1;
                chosen_option = Some(
                    args.get(index)
                        .ok_or_else(|| "Falta el id tras --option".to_string())?
                        .clone(),
                );
            }
            "--date" => {
                index += 1;
                date = args
                    .get(index)
                    .ok_or_else(|| "Falta la fecha tras --date (YYYY-MM-DD)".to_string())?
                    .clone();
            }
            arg if arg.starts_with("--") => {
                return Err(format!("Opción desconocida en promulgate: {arg}"));
            }
            arg => target_dir = Some(arg.to_string()),
        }
        index += 1;
    }

    let feedback = feedback.build()?;
    let report = promulgate_session(
        session,
        target_dir.as_deref().map(Path::new),
        &date,
        dry_run,
        chosen_option.as_deref(),
        feedback,
    )?;
    print_json(&report)?;
    Ok(0)
}

fn run_close(session: &mut Session, args: &[String]) -> Result<i32, String> {
    let mut feedback = FeedbackArgs::default();
    let mut index = 0usize;
    while index < args.len() {
        if feedback.take(args, &mut index)? {
            index += 1;
            continue;
        }
        return Err(format!("Opción desconocida en close: {}", args[index]));
    }

    let feedback = feedback.build()?;
    let record = close_session(session, feedback)?;
    print_json(&record)?;
    Ok(0)
}

fn run_evals(args: &[String]) -> Result<i32, String> {
    let subcommand = args.first().map(String::as_str).unwrap_or("");
    if subcommand != "report" {
        return Err(
            "Uso: parlamento evals report [--project <ruta|hash>] [--file <ruta-evals.jsonl>]"
                .into(),
        );
    }
    let mut project_filter: Option<String> = None;
    let mut file_override: Option<String> = None;
    let mut index = 1usize;
    while index < args.len() {
        match args[index].as_str() {
            "--project" => {
                index += 1;
                project_filter = Some(
                    args.get(index)
                        .ok_or_else(|| "Falta la ruta o hash tras --project".to_string())?
                        .clone(),
                );
            }
            "--file" => {
                index += 1;
                file_override = Some(
                    args.get(index)
                        .ok_or_else(|| "Falta la ruta del archivo tras --file".to_string())?
                        .clone(),
                );
            }
            arg => return Err(format!("Opción desconocida en evals report: {arg}")),
        }
        index += 1;
    }
    let report = service::evals_report(
        project_filter.as_deref(),
        file_override.as_deref().map(Path::new),
    )?;
    print_json(&report)?;
    Ok(0)
}

fn run_cervantes(args: &[String]) -> Result<i32, String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    match sub {
        "check" => {
            let mut repo = cwd;
            let mut target_file: Option<String> = None;
            let mut commit_msg: Option<String> = None;
            let mut as_json = false;
            let mut i = 1usize;
            while i < args.len() {
                match args[i].as_str() {
                    "--repo" => {
                        i += 1;
                        repo = Path::new(
                            args.get(i).ok_or_else(|| "Falta ruta tras --repo".to_string())?,
                        )
                        .to_path_buf();
                    }
                    "--commit-msg" => {
                        i += 1;
                        commit_msg = Some(
                            args.get(i)
                                .ok_or_else(|| "Falta mensaje tras --commit-msg".to_string())?
                                .clone(),
                        );
                    }
                    "--json" => as_json = true,
                    arg if !arg.starts_with("--") && target_file.is_none() => {
                        target_file = Some(arg.to_string());
                    }
                    arg => return Err(format!("Opción desconocida en cervantes check: {arg}")),
                }
                i += 1;
            }
            let output = if let Some(msg) = commit_msg {
                cervantes::check_commit_in_repo(&repo, &msg)?
            } else if let Some(file) = target_file {
                cervantes::check_file_in_repo(&repo, &file)?
            } else {
                return Err(
                    "Uso: parlamento cervantes check <archivo|--commit-msg <msg>> [--repo <dir>] [--json]"
                        .into(),
                );
            };
            if as_json {
                print_json(&output)?;
            } else {
                println!("{}", output.compact);
            }
            Ok(if output.report.verdict == cervantes_core::Verdict::Rejected {
                2
            } else {
                0
            })
        }
        "hook" => {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| format!("Error leyendo stdin del hook: {e}"))?;
            let result = cervantes::handle_post_tool_use_hook(&buf)?;
            if let Some(out) = result.stdout {
                println!("{out}");
            }
            if let Some(err) = result.stderr {
                eprintln!("{err}");
            }
            Ok(result.exit_code)
        }
        "rewrite" => {
            let mut repo = cwd;
            let mut target_file: Option<String> = None;
            let mut backend = cervantes::HeadlessBackend::Claude;
            let mut apply = false;
            let mut i = 1usize;
            while i < args.len() {
                match args[i].as_str() {
                    "--repo" => {
                        i += 1;
                        repo = Path::new(
                            args.get(i).ok_or_else(|| "Falta ruta tras --repo".to_string())?,
                        )
                        .to_path_buf();
                    }
                    "--backend" => {
                        i += 1;
                        let raw = args
                            .get(i)
                            .ok_or_else(|| "Falta valor tras --backend".to_string())?;
                        backend = cervantes::HeadlessBackend::parse(raw)?;
                    }
                    "--apply" => apply = true,
                    arg if !arg.starts_with("--") && target_file.is_none() => {
                        target_file = Some(arg.to_string());
                    }
                    arg => return Err(format!("Opción desconocida en cervantes rewrite: {arg}")),
                }
                i += 1;
            }
            let file = target_file.ok_or_else(|| {
                "Uso: parlamento cervantes rewrite <archivo> [--repo <dir>] [--backend claude|cursor] [--apply]".to_string()
            })?;
            let output = cervantes::rewrite_file(&repo, &file, backend, apply)?;
            print_json(&output)?;
            Ok(0)
        }
        "install-hooks" => {
            let mut bin_path = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut dry_run = false;
            let mut i = 1usize;
            while i < args.len() {
                match args[i].as_str() {
                    "--bin" => {
                        i += 1;
                        bin_path = Path::new(
                            args.get(i).ok_or_else(|| "Falta ruta tras --bin".to_string())?,
                        )
                        .to_path_buf();
                    }
                    "--dry-run" => dry_run = true,
                    arg => {
                        return Err(format!(
                            "Opción desconocida en cervantes install-hooks: {arg}"
                        ))
                    }
                }
                i += 1;
            }
            let home = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(std::path::PathBuf::from)
                .ok_or_else(|| "No se encontró USERPROFILE ni HOME.".to_string())?;
            let report = cervantes::install_global_hooks(&home, &bin_path, dry_run)?;
            print_json(&report)?;
            Ok(0)
        }
        _ => Err(
            "Uso: parlamento cervantes <check|hook|rewrite|install-hooks> ...".into(),
        ),
    }
}

/// Puerta humana. Solo funciona en una terminal: un agente sin TTY no puede aprobarse a sí mismo.
fn run_gate(args: &[String]) -> Result<i32, String> {
    use std::io::Write;
    let dir = gate::gate_dir()?;
    let requests = gate::pending(&dir)?;
    match args.first().map(String::as_str) {
        Some("list") => {
            let listed: Vec<_> = requests
                .iter()
                .map(|r| serde_json::json!({ "id": r.id, "op": r.op, "created": r.created, "approved": r.approved_at.is_some() }))
                .collect();
            print_json(&listed)?;
            return Ok(0);
        }
        Some("deny") => {
            let id = args.get(1).ok_or("E_USAGE: parlamento gate deny <id>")?;
            gate::deny(&dir, id)?;
            eprintln!("Solicitud {id} rechazada.");
            return Ok(0);
        }
        Some(other) => return Err(format!("E_USAGE: subcomando de gate desconocido: {other}")),
        None => {}
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Err("E_TTY: `parlamento gate` es del humano y solo se aprueba en una terminal interactiva.".into());
    }
    let waiting: Vec<_> = requests.iter().filter(|r| r.approved_at.is_none()).collect();
    if waiting.is_empty() {
        println!("No hay solicitudes pendientes.");
        return Ok(0);
    }
    let mut stdout = std::io::stdout();
    for request in waiting {
        println!("\n\x1b[1mPuerta humana\x1b[0m · solicitud {} · {}", request.id, request.op);
        match request.op.as_str() {
            "census.scan" => print_notice(),
            "census.adopt" => eprintln!("Cambia los asientos de las cámaras y de logic-colosseum por la investidura propuesta (`parlamento census` la muestra)."),
            "census.reset" => eprintln!("Borra el perfil del censo y los asientos fijados; las cámaras vuelven al catálogo."),
            _ => {}
        }
        let _ = stdout.flush();
        if !ask_permission(&format!("¿Autorizas `{}`?", request.op)) {
            gate::deny(&dir, &request.id)?;
            println!("Rechazada. El agente recibirá E_CONSENT.");
            continue;
        }
        let code = gate::approve(&dir, &request.id)?;
        println!(
            "\n   ┌────────────────────────┐\n   │   \x1b[1;38;2;190;242;100m{code}\x1b[0m            │\n   └────────────────────────┘\n   Díselo al agente. Vale una vez, solo para `{}`, durante 10 minutos.",
            request.op
        );
    }
    Ok(0)
}

fn run_floor(args: &[String]) -> Result<i32, String> {
    let folder = args.first().filter(|a| !a.starts_with("--")).ok_or("E_USAGE: parlamento floor <carpeta> [--follow] [--seat <cámara>]")?;
    let follow = args.iter().any(|a| a == "--follow");
    let seat = args.iter().position(|a| a == "--seat").and_then(|i| args.get(i + 1)).map(String::as_str);
    let session = load_session(Path::new(folder))?;
    let mut seen = 0usize;
    loop {
        let events = agentic::read_events(&session.directory);
        for event in events.iter().skip(seen) {
            if agentic::event_matches(event, seat) {
                println!("{event}");
            }
        }
        seen = events.len();
        let closed = matches!(load_session(Path::new(folder))?.state.as_str(), "promulgated" | "aborted");
        if !follow || closed {
            return Ok(0);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Espejo para el humano: un tablero de solo lectura que se refresca cada segundo.
fn run_watch(args: &[String]) -> Result<i32, String> {
    let folder = args.first().filter(|a| !a.starts_with("--")).ok_or("E_USAGE: parlamento watch <carpeta> [--once]")?;
    let live = std::io::stdout().is_terminal() && !args.iter().any(|a| a == "--once");
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    loop {
        let session = load_session(Path::new(folder))?;
        let status = session_status(&session)?;
        let frame = agentic::mirror(&session, &status, color);
        if live {
            println!("\x1b[2J\x1b[H{frame}");
        } else {
            println!("{frame}");
        }
        if !live || matches!(session.state.as_str(), "promulgated" | "aborted") {
            return Ok(0);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
