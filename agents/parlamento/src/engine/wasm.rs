use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

pub const DEFAULT_MAX_MEMORY_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_MAX_TABLES: usize = 4;
pub const DEFAULT_MAX_TABLE_ELEMENTS: u32 = 1_024;
pub const DEFAULT_MAX_INSTANCES: usize = 4;
pub const DEFAULT_FUEL_LIMIT: u64 = 10_000_000;
pub const DEFAULT_MAX_GRAPH_BYTES: usize = 512 * 1024;
pub const DEFAULT_MAX_CHANGESET_BYTES: usize = 256 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
const WASM_RAM_CACHE_CAP: usize = 4;

pub struct CompiledWasm {
    engine: Engine,
    module: Module,
}

static WASM_CACHE: OnceLock<Mutex<Vec<(String, Arc<CompiledWasm>)>>> = OnceLock::new();

fn wasm_cache() -> &'static Mutex<Vec<(String, Arc<CompiledWasm>)>> {
    WASM_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn wasm_ram_cache_len() -> usize {
    wasm_cache().lock().map(|g| g.len()).unwrap_or(0)
}

pub fn compile_wasm(wasm_bytes: &[u8]) -> Result<CompiledWasm, String> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);

    let module = Module::new(&engine, wasm_bytes)
        .map_err(|e| format!("E_WASM_MODULE: módulo WASM inválido: {e}"))?;

    // Strict invariant: zero host imports allowed (no WASI, no I/O, no blocking host calls).
    if let Some(imp) = module.imports().next() {
        return Err(format!(
            "E_WASM_IMPORTS: el módulo declara import no autorizado `{}.{}` (cero imports permitidos)",
            imp.module(),
            imp.name()
        ));
    }

    Ok(CompiledWasm { engine, module })
}

pub fn get_or_compile_wasm(wasm_hash: &str, wasm_path: &Path) -> Result<Arc<CompiledWasm>, String> {
    if let Ok(guard) = wasm_cache().lock() {
        if let Some((_, compiled)) = guard.iter().find(|(h, _)| h == wasm_hash) {
            return Ok(Arc::clone(compiled));
        }
    }
    let wasm_bytes = fs::read(wasm_path).map_err(|e| e.to_string())?;
    let compiled = Arc::new(compile_wasm(&wasm_bytes)?);
    if let Ok(mut guard) = wasm_cache().lock() {
        if !guard.iter().any(|(h, _)| h == wasm_hash) {
            if guard.len() >= WASM_RAM_CACHE_CAP {
                guard.remove(0);
            }
            guard.push((wasm_hash.to_string(), Arc::clone(&compiled)));
        }
    }
    Ok(compiled)
}

#[derive(Debug, Clone)]
pub struct WasmLimits {
    pub max_memory_bytes: usize,
    pub fuel_limit: u64,
    pub max_graph_bytes: usize,
    pub max_changeset_bytes: usize,
    pub max_output_bytes: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            fuel_limit: DEFAULT_FUEL_LIMIT,
            max_graph_bytes: DEFAULT_MAX_GRAPH_BYTES,
            max_changeset_bytes: DEFAULT_MAX_CHANGESET_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleVerdict {
    pub rule_id: String,
    pub adr_id: String,
    pub status: String,
    pub message: String,
}

pub fn run_wasm_check(
    wasm_bytes: &[u8],
    graph_bytes: &[u8],
    changeset_bytes: &[u8],
    limits: &WasmLimits,
) -> Result<Vec<RuleVerdict>, String> {
    let compiled = compile_wasm(wasm_bytes)?;
    run_compiled_wasm(&compiled, graph_bytes, changeset_bytes, limits)
}

pub fn run_compiled_wasm(
    compiled: &CompiledWasm,
    graph_bytes: &[u8],
    changeset_bytes: &[u8],
    limits: &WasmLimits,
) -> Result<Vec<RuleVerdict>, String> {
    if graph_bytes.len() > limits.max_graph_bytes {
        return Err(format!(
            "E_WASM_INPUT_CAP: graph_bytes ({}) supera el tope ({})",
            graph_bytes.len(),
            limits.max_graph_bytes
        ));
    }
    if changeset_bytes.len() > limits.max_changeset_bytes {
        return Err(format!(
            "E_WASM_INPUT_CAP: changeset_bytes ({}) supera el tope ({})",
            changeset_bytes.len(),
            limits.max_changeset_bytes
        ));
    }

    let engine = &compiled.engine;
    let module = &compiled.module;

    let store_limits: StoreLimits = StoreLimitsBuilder::new()
        .memory_size(limits.max_memory_bytes)
        .tables(DEFAULT_MAX_TABLES)
        .table_elements(DEFAULT_MAX_TABLE_ELEMENTS)
        .instances(DEFAULT_MAX_INSTANCES)
        .build();

    let mut store = Store::new(engine, store_limits);
    store.limiter(|lim| lim);
    store
        .set_fuel(limits.fuel_limit)
        .map_err(|e| format!("E_WASM_FUEL: no se pudo fijar fuel: {e}"))?;

    let linker = Linker::<StoreLimits>::new(engine);
    let instance = linker
        .instantiate(&mut store, module)
        .map_err(|e| format!("E_WASM_INSTANTIATE: {e}"))?
        .start(&mut store)
        .map_err(|e| format!("E_WASM_START: {e}"))?;

    let memory = instance
        .get_memory(&store, "memory")
        .ok_or_else(|| "E_WASM_ABI: falta export `memory`".to_string())?;
    let alloc = instance
        .get_typed_func::<i32, i32>(&store, "alloc")
        .map_err(|e| format!("E_WASM_ABI: falta export `alloc(i32) -> i32`: {e}"))?;
    let check = instance
        .get_typed_func::<(i32, i32, i32, i32), i64>(&store, "check")
        .map_err(|e| format!("E_WASM_ABI: falta export `check(i32,i32,i32,i32) -> i64`: {e}"))?;

    let graph_len = i32::try_from(graph_bytes.len())
        .map_err(|_| "E_WASM_INPUT_CAP: graph_bytes excede i32".to_string())?;
    let changeset_len = i32::try_from(changeset_bytes.len())
        .map_err(|_| "E_WASM_INPUT_CAP: changeset_bytes excede i32".to_string())?;

    let graph_ptr = alloc
        .call(&mut store, graph_len)
        .map_err(map_wasm_trap)?;
    memory
        .write(&mut store, graph_ptr as usize, graph_bytes)
        .map_err(|e| format!("E_WASM_MEMORY: error escribiendo graph_bytes: {e}"))?;

    let changeset_ptr = alloc
        .call(&mut store, changeset_len)
        .map_err(map_wasm_trap)?;
    memory
        .write(&mut store, changeset_ptr as usize, changeset_bytes)
        .map_err(|e| format!("E_WASM_MEMORY: error escribiendo changeset_bytes: {e}"))?;

    let packed = check
        .call(&mut store, (graph_ptr, graph_len, changeset_ptr, changeset_len))
        .map_err(map_wasm_trap)?;

    let out_ptr = ((packed as u64) >> 32) as usize;
    let out_len = ((packed as u64) & 0xffff_ffff) as usize;

    if out_len > limits.max_output_bytes {
        return Err(format!(
            "E_WASM_OUTPUT_CAP: verdicts_json ({out_len} B) supera el tope ({} B)",
            limits.max_output_bytes
        ));
    }

    let mut out_buf = vec![0u8; out_len];
    memory
        .read(&store, out_ptr, &mut out_buf)
        .map_err(|e| format!("E_WASM_MEMORY: error leyendo verdicts_json: {e}"))?;

    serde_json::from_slice::<Vec<RuleVerdict>>(&out_buf)
        .map_err(|e| format!("E_WASM_OUTPUT_PARSE: verdicts_json inválido: {e}"))
}

fn map_wasm_trap(err: wasmi::Error) -> String {
    let msg = err.to_string();
    if msg.to_ascii_lowercase().contains("fuel") {
        format!("E_WASM_FUEL: fuel agotado ({msg})")
    } else if msg.to_ascii_lowercase().contains("memory") {
        format!("E_WASM_MEMORY: límite de memoria excedido ({msg})")
    } else {
        format!("E_WASM_TRAP: {msg}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_module_with_host_import() {
        let wasm = wat::parse_str(
            r#"
            (module
              (import "env" "log" (func $log (param i32)))
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) (i32.const 0))
              (func (export "check") (param i32 i32 i32 i32) (result i64) (i64.const 0))
            )
            "#,
        )
        .unwrap();
        let err = run_wasm_check(&wasm, b"{}", b"{}", &WasmLimits::default()).unwrap_err();
        assert!(err.starts_with("E_WASM_IMPORTS:"), "got: {err}");
    }

    #[test]
    fn rejects_infinite_loop_by_fuel() {
        let wasm = wat::parse_str(
            r#"
            (module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "check") (param i32 i32 i32 i32) (result i64)
                (loop $l (br $l))
                (i64.const 0)
              )
            )
            "#,
        )
        .unwrap();
        let limits = WasmLimits {
            fuel_limit: 10_000,
            ..Default::default()
        };
        let err = run_wasm_check(&wasm, b"{}", b"{}", &limits).unwrap_err();
        assert!(err.starts_with("E_WASM_FUEL:"), "got: {err}");
    }

    #[test]
    fn rejects_memory_grow_over_64mb() {
        // 1100 pages * 64 KiB = 70.4 MiB > 64 MiB -> memory.grow returns -1; module traps on -1.
        let wasm = wat::parse_str(
            r#"
            (module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "check") (param i32 i32 i32 i32) (result i64)
                (if (i32.eq (memory.grow (i32.const 1100)) (i32.const -1))
                  (then (unreachable))
                )
                (i64.const 0)
              )
            )
            "#,
        )
        .unwrap();
        let err = run_wasm_check(&wasm, b"{}", b"{}", &WasmLimits::default()).unwrap_err();
        assert!(
            err.starts_with("E_WASM_TRAP:") || err.starts_with("E_WASM_MEMORY:"),
            "got: {err}"
        );
    }

    #[test]
    fn rejects_output_exceeding_byte_cap() {
        let wasm = wat::parse_str(
            r#"
            (module
              (memory (export "memory") 2)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "check") (param i32 i32 i32 i32) (result i64)
                ;; out_ptr = 0, out_len = 100000 (> default 65536 cap)
                (i64.const 100000)
              )
            )
            "#,
        )
        .unwrap();
        let err = run_wasm_check(&wasm, b"{}", b"{}", &WasmLimits::default()).unwrap_err();
        assert!(err.starts_with("E_WASM_OUTPUT_CAP:"), "got: {err}");
    }
}
