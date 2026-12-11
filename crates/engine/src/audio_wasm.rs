//! WASM plugins of the audio filters: a stage `{"kind": "wasm", "module", "params"}` of a chain runs
//! a WebAssembly module a pack brings (see `docs/plans/spec-audio-wasm-plugin-vi.md`).
//!
//! # ABI, version 1
//!
//! Samples are `f32`, stereo interleaved, at [`MIX_SAMPLE_RATE`]. A module exports `memory` and:
//!
//! | Export | Type | Does |
//! |---|---|---|
//! | `gpufx_abi_version` | `() -> i32` | returns 1 |
//! | `gpufx_param_count` | `() -> i32` | the number of parameters, at most [`MAX_WASM_PARAMS`] |
//! | `gpufx_param_info` | `(i32 index, i32 out_ptr) -> i32` | writes [`PARAM_INFO_BYTES`] bytes at `out_ptr`: the id (UTF-8, `[a-z0-9_]`, padded with zero bytes, 32 bytes), then `f32` min, max and default, little endian; 0 when fine |
//! | `gpufx_alloc` | `(i32 bytes) -> i32` | a block of memory the editor writes into |
//! | `gpufx_init` | `(i32 sample_rate, i32 channels, i32 max_frames, i32 params_ptr) -> i32` | starts with the `f32` parameters at `params_ptr`, in the order of `gpufx_param_info`; 0 when fine |
//! | `gpufx_reset` | `()` | forgets every state |
//! | `gpufx_process` | `(i32 in_ptr, i32 out_ptr, i32 frames, i64 clip_frame) -> i32` | processes `frames` (at most `max_frames`) frames; `clip_frame` is the first one counted from the start of the clip's audio, in timeline samples; 0 when fine |
//!
//! `gpufx_tail_seconds: () -> f32` is optional: how long the plugin rings after its input stops,
//! for the preroll ([`DEFAULT_TAIL_SECONDS`] without it). The only import allowed is
//! `env.abort(i32, i32, i32, i32)` (what AssemblyScript emits), which stops the call with an error.
//!
//! # Determinism and safety
//!
//! The engine compiles with NaN canonicalisation and without threads or relaxed SIMD, so a module
//! gives the same samples on every machine. Every call has a budget of fuel (counted
//! instructions, the same on every machine, unlike a clock) and an instance has at most
//! [`MAX_WASM_MEMORY`] of memory. A plugin (module and values) that cannot start, traps, returns
//! an error, runs out of fuel or writes a sample that is not finite is marked failed for the rest of
//! the process ([`audio_plugin_failure`]): its stage then gives silence, never its dry input, the
//! failure is reported once ([`take_audio_plugin_errors`]), and an export refuses a project that
//! uses it (see [`crate::audio_filter_problems`]).
//!
//! A module is compiled once per process, cached by its bytes. Each thread keeps its own instances
//! (a run takes one, calls `gpufx_reset` and gives it back when it is done).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use wasmtime::{Config, Engine, ExternType, Instance, Linker, Memory, Module, OptLevel, Store, StoreLimits, StoreLimitsBuilder, TypedFunc, ValType};

use crate::audio_schedule::{MIX_CHANNELS, MIX_SAMPLE_RATE};

/// The ABI version this build runs.
pub const WASM_ABI_VERSION: i32 = 1;
/// The largest module file a pack may hold.
pub const MAX_WASM_MODULE_BYTES: usize = 8 * 1024 * 1024;
/// The most memory one instance may have.
pub const MAX_WASM_MEMORY: usize = 64 * 1024 * 1024;
/// The most parameters a module may declare.
pub const MAX_WASM_PARAMS: usize = 64;
/// The bytes `gpufx_param_info` writes.
pub const PARAM_INFO_BYTES: usize = 44;
/// The bytes of a parameter id in it.
pub const PARAM_ID_BYTES: usize = 32;
/// The tail of a module without `gpufx_tail_seconds`.
pub const DEFAULT_TAIL_SECONDS: f32 = 3.0;
/// The most frames one `gpufx_process` call gets.
pub const WASM_MAX_FRAMES: usize = 4800;

/// Fuel for `gpufx_init`, `gpufx_reset` and the calls that describe the module.
const SETUP_FUEL: u64 = 200_000_000;
/// Fuel for one `gpufx_process` call: a base and this much per frame (a plugin that needs more than
/// this is far slower than real time anyway).
const PROCESS_FUEL_BASE: u64 = 1_000_000;
const PROCESS_FUEL_PER_FRAME: u64 = 20_000;
/// Idle instances a thread keeps of one plugin.
const POOLED_PER_PLUGIN: usize = 4;

/// One parameter a module declares.
#[derive(Debug, Clone, PartialEq)]
pub struct WasmParam {
    pub id: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// A checked, compiled module.
pub struct WasmModule {
    /// Unique in the process, for the instances each thread keeps.
    serial: u64,
    /// A hash of the bytes.
    hash: u64,
    module: Module,
    pub params: Vec<WasmParam>,
    pub tail_seconds: f32,
}

impl std::fmt::Debug for WasmModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmModule").field("hash", &format_args!("{:016x}", self.hash)).field("params", &self.params).field("tail_seconds", &self.tail_seconds).finish()
    }
}

impl WasmModule {
    /// The values of the parameters, in the module's order: its defaults, with `given` over them.
    /// An id the module does not declare, or a value out of its range, is an error.
    pub fn resolve(&self, given: &BTreeMap<String, f64>) -> Result<Vec<f32>, String> {
        for id in given.keys() {
            if !self.params.iter().any(|param| param.id == *id) {
                return Err(format!("the module has no parameter \"{id}\""));
            }
        }
        self.params
            .iter()
            .map(|param| match given.get(&param.id) {
                None => Ok(param.default),
                Some(&value) if value.is_finite() && (f64::from(param.min)..=f64::from(param.max)).contains(&value) => Ok(value as f32),
                Some(&value) => Err(format!("the parameter \"{}\" must be from {} to {}, not {value}", param.id, param.min, param.max)),
            })
            .collect()
    }

    /// The samples a run should start before a chunk for the plugin's memory to fill.
    pub fn preroll_samples(&self) -> f64 {
        f64::from(self.tail_seconds) * MIX_SAMPLE_RATE as f64
    }
}

/// One parameter of a `wasm` stage as its pack declares it for the inspector: the same id and
/// range as the module's (checked by [`check_controls`]), a label and how to step it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WasmControl {
    pub id: String,
    /// The key of the label in the pack's language files.
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// Checks `controls` on their own: ids, labels, ranges and steps.
pub fn check_control_fields(controls: &[WasmControl]) -> Result<(), String> {
    if controls.len() > MAX_WASM_PARAMS {
        return Err(format!("wasm.controls lists {} parameters, more than the {MAX_WASM_PARAMS} allowed", controls.len()));
    }
    let mut ids = HashSet::new();
    for control in controls {
        let id = &control.id;
        if id.is_empty() || id.len() > PARAM_ID_BYTES || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            return Err(format!("wasm.controls: \"{id}\" is not an id of [a-z0-9_], at most {PARAM_ID_BYTES} bytes"));
        }
        if !ids.insert(id.as_str()) {
            return Err(format!("wasm.controls: \"{id}\" is listed twice"));
        }
        if control.label.trim().is_empty() {
            return Err(format!("wasm.controls: \"{id}\" has no label"));
        }
        if !(control.min.is_finite() && control.max.is_finite() && control.default.is_finite() && control.min <= control.default && control.default <= control.max) {
            return Err(format!("wasm.controls: \"{id}\" needs finite min <= default <= max"));
        }
        if control.step.is_some_and(|step| !(step.is_finite() && step > 0.0)) {
            return Err(format!("wasm.controls: the step of \"{id}\" must be above 0"));
        }
    }
    Ok(())
}

/// Checks that `controls` declare exactly the parameters of `module`, with the same ranges and
/// defaults (compared as `f32`, what the module gets).
pub fn check_controls(module: &WasmModule, controls: &[WasmControl]) -> Result<(), String> {
    for param in &module.params {
        let Some(control) = controls.iter().find(|control| control.id == param.id) else {
            return Err(format!("the module has the parameter \"{}\", which wasm.controls does not declare", param.id));
        };
        let same = |a: f64, b: f32| (a as f32).to_bits() == b.to_bits() || a as f32 == b;
        if !(same(control.min, param.min) && same(control.max, param.max) && same(control.default, param.default)) {
            return Err(format!(
                "wasm.controls declares \"{}\" as {} to {} (default {}), the module as {} to {} (default {})",
                param.id, control.min, control.max, control.default, param.min, param.max, param.default
            ));
        }
    }
    if let Some(control) = controls.iter().find(|control| !module.params.iter().any(|param| param.id == control.id)) {
        return Err(format!("wasm.controls declares \"{}\", which the module does not have", control.id));
    }
    Ok(())
}

/// A module with the values of its parameters: what a `wasm` stage runs.
#[derive(Debug)]
pub struct WasmPlugin {
    /// The module's file name, for the reports.
    pub name: String,
    pub module: Arc<WasmModule>,
    pub values: Vec<f32>,
}

impl WasmPlugin {
    /// Checks the values a clip sets for this plugin: each id of `given` the module has must be a
    /// finite number in its range. Ids the module does not have are not checked here (another
    /// stage of the chain may have them; [`crate::FilterChain::check_clip_params`] checks that).
    pub fn check_values(&self, given: &BTreeMap<String, f64>) -> Result<(), String> {
        for param in &self.module.params {
            if let Some(&value) = given.get(&param.id) {
                if !(value.is_finite() && (f64::from(param.min)..=f64::from(param.max)).contains(&value)) {
                    return Err(format!("the parameter \"{}\" must be from {} to {}, not {value}", param.id, param.min, param.max));
                }
            }
        }
        Ok(())
    }

    /// Whether the module declares parameter `id`.
    pub fn has_param(&self, id: &str) -> bool {
        self.module.params.iter().any(|param| param.id == id)
    }

    /// The same module with the values of `given` over this plugin's. Callers check them first
    /// ([`WasmPlugin::check_values`]); a value out of range is still held to it here so the module
    /// never gets one, and ids the module does not have are left out.
    pub fn with_values(&self, given: &BTreeMap<String, f64>) -> WasmPlugin {
        let values = self
            .module
            .params
            .iter()
            .zip(&self.values)
            .map(|(param, value)| match given.get(&param.id) {
                Some(&wanted) if wanted.is_finite() => (wanted as f32).clamp(param.min, param.max),
                _ => *value,
            })
            .collect();
        WasmPlugin { name: self.name.clone(), module: self.module.clone(), values }
    }

    fn key(&self) -> (u64, Vec<u32>) {
        (self.module.serial, self.values.iter().map(|value| value.to_bits()).collect())
    }
}

/// The loaded plugin of a `wasm` stage, filled in by the reader of packs; empty as read from JSON.
/// Two are equal when they run the same bytes with the same values.
#[derive(Debug, Clone, Default)]
pub struct WasmSlot(pub Option<Arc<WasmPlugin>>);

impl PartialEq for WasmSlot {
    fn eq(&self, other: &Self) -> bool {
        let key = |slot: &WasmSlot| slot.0.as_ref().map(|plugin| (plugin.module.hash, plugin.values.iter().map(|value| value.to_bits()).collect::<Vec<_>>()));
        key(self) == key(other)
    }
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        // Threads are off: the `threads` feature of wasmtime is not built, which is their default.
        let mut config = Config::new();
        config
            .cranelift_opt_level(OptLevel::Speed)
            .cranelift_nan_canonicalization(true)
            .wasm_relaxed_simd(false)
            .consume_fuel(true);
        Engine::new(&config).expect("the wasmtime configuration is valid")
    })
}

fn bytes_hash(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Whether `name` may name a module: a plain file name ending in `.wasm` (it lies in the `wasm`
/// folder of its pack).
pub fn is_wasm_module_name(name: &str) -> bool {
    name.len() <= 128
        && name.len() > ".wasm".len()
        && name.ends_with(".wasm")
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Compiles and checks module `bytes`, or takes it from the cache of the process.
pub fn load_wasm_module(bytes: &[u8]) -> Result<Arc<WasmModule>, String> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Vec<(Arc<[u8]>, Arc<WasmModule>)>>>> = OnceLock::new();
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    if bytes.len() > MAX_WASM_MODULE_BYTES {
        return Err(format!("the module is {} bytes, more than the {MAX_WASM_MODULE_BYTES} allowed", bytes.len()));
    }
    let hash = bytes_hash(bytes);
    let cache = CACHE.get_or_init(Default::default);
    if let Some(found) = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&hash).and_then(|list| list.iter().find(|(kept, _)| **kept == *bytes).map(|(_, module)| module.clone())) {
        return Ok(found);
    }
    let module = Module::from_binary(engine(), bytes).map_err(|e| format!("the module does not compile: {e}"))?;
    check_imports(&module)?;
    check_exports(&module)?;
    let mut loaded = WasmModule { serial: SERIAL.fetch_add(1, Ordering::Relaxed), hash, module, params: Vec::new(), tail_seconds: DEFAULT_TAIL_SECONDS };
    describe(&mut loaded)?;
    // Another thread may have compiled the same bytes meanwhile: the first one kept wins, so every
    // caller gets the same module.
    let mut cache = cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let list = cache.entry(hash).or_default();
    if let Some((_, found)) = list.iter().find(|(kept, _)| **kept == *bytes) {
        return Ok(found.clone());
    }
    let loaded = Arc::new(loaded);
    list.push((Arc::from(bytes), loaded.clone()));
    Ok(loaded)
}

fn signature(params: &[ValType], results: &[ValType], ty: &ExternType) -> bool {
    let ExternType::Func(func) = ty else { return false };
    let same = |a: &mut dyn ExactSizeIterator<Item = ValType>, b: &[ValType]| a.len() == b.len() && a.zip(b).all(|(x, y)| ValType::eq(&x, y));
    same(&mut func.params(), params) && same(&mut func.results(), results)
}

fn check_imports(module: &Module) -> Result<(), String> {
    use ValType::I32;
    for import in module.imports() {
        let allowed = import.module() == "env" && import.name() == "abort" && signature(&[I32, I32, I32, I32], &[], &import.ty());
        if !allowed {
            return Err(format!("the module imports \"{}.{}\", which plugins may not", import.module(), import.name()));
        }
    }
    Ok(())
}

fn check_exports(module: &Module) -> Result<(), String> {
    use ValType::{F32, I32, I64};
    let wanted: [(&str, &[ValType], &[ValType]); 7] = [
        ("gpufx_abi_version", &[], &[I32]),
        ("gpufx_param_count", &[], &[I32]),
        ("gpufx_param_info", &[I32, I32], &[I32]),
        ("gpufx_alloc", &[I32], &[I32]),
        ("gpufx_init", &[I32, I32, I32, I32], &[I32]),
        ("gpufx_reset", &[], &[]),
        ("gpufx_process", &[I32, I32, I32, I64], &[I32]),
    ];
    for (name, params, results) in wanted {
        match module.get_export(name) {
            Some(ty) if signature(params, results, &ty) => {}
            Some(_) => return Err(format!("the export \"{name}\" has the wrong type")),
            None => return Err(format!("the module does not export \"{name}\"")),
        }
    }
    match module.get_export("gpufx_tail_seconds") {
        None => {}
        Some(ty) if signature(&[], &[F32], &ty) => {}
        Some(_) => return Err("the export \"gpufx_tail_seconds\" has the wrong type".to_owned()),
    }
    match module.get_export("memory") {
        Some(ExternType::Memory(memory)) if !memory.is_64() && !memory.is_shared() => Ok(()),
        Some(_) => Err("the export \"memory\" is not a 32-bit memory".to_owned()),
        None => Err("the module does not export \"memory\"".to_owned()),
    }
}

struct Limits {
    limits: StoreLimits,
}

/// A running instance of a plugin, with the buffers it was given.
struct Running {
    store: Store<Limits>,
    memory: Memory,
    reset: TypedFunc<(), ()>,
    process: TypedFunc<(i32, i32, i32, i64), i32>,
    input: usize,
    output: usize,
}

fn call_error(what: &str, e: wasmtime::Error) -> String {
    format!("{what} failed: {e}")
}

fn status(what: &str, code: i32) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("{what} returned the error {code}"))
    }
}

fn new_store() -> Store<Limits> {
    let limits = StoreLimitsBuilder::new().memory_size(MAX_WASM_MEMORY).memories(1).instances(1).tables(8).table_elements(1 << 20).build();
    let mut store = Store::new(engine(), Limits { limits });
    store.limiter(|state| &mut state.limits);
    store
}

fn instantiate(module: &WasmModule, store: &mut Store<Limits>) -> Result<Instance, String> {
    let mut linker: Linker<Limits> = Linker::new(engine());
    linker
        .func_wrap("env", "abort", |_: i32, _: i32, _: i32, _: i32| -> wasmtime::Result<()> { Err(wasmtime::Error::msg("the plugin called abort")) })
        .map_err(|e| e.to_string())?;
    store.set_fuel(SETUP_FUEL).map_err(|e| e.to_string())?;
    linker.instantiate(&mut *store, &module.module).map_err(|e| call_error("instantiating the module", e))
}

fn typed<P: wasmtime::WasmParams, R: wasmtime::WasmResults>(instance: &Instance, store: &mut Store<Limits>, name: &str) -> Result<TypedFunc<P, R>, String> {
    instance.get_typed_func::<P, R>(&mut *store, name).map_err(|e| format!("{name}: {e}"))
}

/// Checks the bounds of `len` bytes at `ptr` in `memory`.
fn region(memory: &Memory, store: &Store<Limits>, ptr: i32, len: usize) -> Result<usize, String> {
    let start = u32::try_from(ptr).map_err(|_| format!("the pointer {ptr} is negative"))? as usize;
    if start.checked_add(len).is_some_and(|end| end <= memory.data_size(store)) {
        Ok(start)
    } else {
        Err(format!("{len} bytes at {start} are outside the memory"))
    }
}

fn alloc(instance: &Instance, store: &mut Store<Limits>, memory: &Memory, bytes: usize) -> Result<usize, String> {
    let alloc: TypedFunc<i32, i32> = typed(instance, store, "gpufx_alloc")?;
    let ptr = alloc.call(&mut *store, bytes as i32).map_err(|e| call_error("gpufx_alloc", e))?;
    region(memory, store, ptr, bytes)
}

/// Reads what the module says of itself into `module`, with an instance made for it alone.
fn describe(module: &mut WasmModule) -> Result<(), String> {
    let mut store = new_store();
    let instance = instantiate(module, &mut store)?;
    let memory = instance.get_memory(&mut store, "memory").ok_or("the module does not export \"memory\"")?;
    let version: TypedFunc<(), i32> = typed(&instance, &mut store, "gpufx_abi_version")?;
    let version = version.call(&mut store, ()).map_err(|e| call_error("gpufx_abi_version", e))?;
    if version != WASM_ABI_VERSION {
        return Err(format!("the module is made for ABI version {version}, this editor runs version {WASM_ABI_VERSION}"));
    }
    let count: TypedFunc<(), i32> = typed(&instance, &mut store, "gpufx_param_count")?;
    let count = count.call(&mut store, ()).map_err(|e| call_error("gpufx_param_count", e))?;
    let count = usize::try_from(count).ok().filter(|count| *count <= MAX_WASM_PARAMS).ok_or_else(|| format!("the module declares {count} parameters; 0 to {MAX_WASM_PARAMS} are allowed"))?;
    let info: TypedFunc<(i32, i32), i32> = typed(&instance, &mut store, "gpufx_param_info")?;
    let out = alloc(&instance, &mut store, &memory, PARAM_INFO_BYTES)?;
    let mut ids = HashSet::new();
    for index in 0..count {
        status("gpufx_param_info", info.call(&mut store, (index as i32, out as i32)).map_err(|e| call_error("gpufx_param_info", e))?)?;
        let bytes = memory.data(&store).get(out..out + PARAM_INFO_BYTES).ok_or("the parameter description is outside the memory")?.to_vec();
        let id_bytes = &bytes[..PARAM_ID_BYTES];
        let id_len = id_bytes.iter().position(|b| *b == 0).unwrap_or(PARAM_ID_BYTES);
        let id = std::str::from_utf8(&id_bytes[..id_len]).ok().filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')).ok_or_else(|| format!("parameter {index} has no valid id"))?;
        if id_bytes[id_len..].iter().any(|b| *b != 0) {
            return Err(format!("the id of parameter {index} is not padded with zero bytes"));
        }
        let float = |at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
        let param = WasmParam { id: id.to_owned(), min: float(PARAM_ID_BYTES), max: float(PARAM_ID_BYTES + 4), default: float(PARAM_ID_BYTES + 8) };
        if !(param.min.is_finite() && param.max.is_finite() && param.default.is_finite() && param.min <= param.default && param.default <= param.max) {
            return Err(format!("the parameter \"{}\" needs finite min <= default <= max", param.id));
        }
        if !ids.insert(param.id.clone()) {
            return Err(format!("the parameter \"{}\" is declared twice", param.id));
        }
        module.params.push(param);
    }
    if let Ok(tail) = instance.get_typed_func::<(), f32>(&mut store, "gpufx_tail_seconds") {
        let seconds = tail.call(&mut store, ()).map_err(|e| call_error("gpufx_tail_seconds", e))?;
        if !(seconds.is_finite() && seconds >= 0.0) {
            return Err(format!("gpufx_tail_seconds gave {seconds}"));
        }
        module.tail_seconds = seconds;
    }
    // The module must start with its defaults.
    let defaults: Vec<f32> = module.params.iter().map(|param| param.default).collect();
    start(module, &defaults).map(|_| ())
}

/// A new instance of `module` started with `values`.
fn start(module: &WasmModule, values: &[f32]) -> Result<Running, String> {
    let mut store = new_store();
    let instance = instantiate(module, &mut store)?;
    let memory = instance.get_memory(&mut store, "memory").ok_or("the module does not export \"memory\"")?;
    let buffer = WASM_MAX_FRAMES * MIX_CHANNELS * 4;
    let input = alloc(&instance, &mut store, &memory, buffer)?;
    let output = alloc(&instance, &mut store, &memory, buffer)?;
    let params = alloc(&instance, &mut store, &memory, values.len().max(1) * 4)?;
    for (index, value) in values.iter().enumerate() {
        memory.data_mut(&mut store)[params + index * 4..params + index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    let init: TypedFunc<(i32, i32, i32, i32), i32> = typed(&instance, &mut store, "gpufx_init")?;
    store.set_fuel(SETUP_FUEL).map_err(|e| e.to_string())?;
    status("gpufx_init", init.call(&mut store, (MIX_SAMPLE_RATE as i32, MIX_CHANNELS as i32, WASM_MAX_FRAMES as i32, params as i32)).map_err(|e| call_error("gpufx_init", e))?)?;
    let reset = typed(&instance, &mut store, "gpufx_reset")?;
    let process = typed(&instance, &mut store, "gpufx_process")?;
    Ok(Running { store, memory, reset, process, input, output })
}

impl Running {
    fn reset(&mut self) -> Result<(), String> {
        self.store.set_fuel(SETUP_FUEL).map_err(|e| e.to_string())?;
        self.reset.call(&mut self.store, ()).map_err(|e| call_error("gpufx_reset", e))
    }

    /// Runs `frames` (at most [`WASM_MAX_FRAMES`]) in place.
    fn process(&mut self, clip_frame: i64, frames: &mut [[f64; 2]]) -> Result<(), String> {
        let bytes = frames.len() * MIX_CHANNELS * 4;
        // The plugin may have grown or not: check the buffers each time.
        region(&self.memory, &self.store, self.input as i32, bytes)?;
        region(&self.memory, &self.store, self.output as i32, bytes)?;
        {
            let data = self.memory.data_mut(&mut self.store);
            for (i, frame) in frames.iter().enumerate() {
                for (channel, value) in frame.iter().enumerate() {
                    let at = self.input + (i * MIX_CHANNELS + channel) * 4;
                    data[at..at + 4].copy_from_slice(&(*value as f32).to_le_bytes());
                }
            }
        }
        self.store.set_fuel(PROCESS_FUEL_BASE + PROCESS_FUEL_PER_FRAME * frames.len() as u64).map_err(|e| e.to_string())?;
        let code = self.process.call(&mut self.store, (self.input as i32, self.output as i32, frames.len() as i32, clip_frame)).map_err(|e| call_error("gpufx_process", e))?;
        status("gpufx_process", code)?;
        region(&self.memory, &self.store, self.output as i32, bytes)?;
        let data = self.memory.data(&self.store);
        for (i, frame) in frames.iter_mut().enumerate() {
            for (channel, value) in frame.iter_mut().enumerate() {
                let at = self.output + (i * MIX_CHANNELS + channel) * 4;
                let sample = f32::from_le_bytes(data[at..at + 4].try_into().expect("four bytes"));
                if !sample.is_finite() {
                    return Err(format!("gpufx_process wrote {sample} (frame {i}, channel {channel}); samples must be finite"));
                }
                *value = f64::from(sample);
            }
        }
        Ok(())
    }
}

thread_local! {
    /// The idle instances of this thread, by plugin.
    static POOL: std::cell::RefCell<HashMap<(u64, Vec<u32>), Vec<Running>>> = Default::default();
}

/// The plugins that failed in this process, by [`WasmPlugin::key`], with why; and the reports not
/// taken yet.
#[derive(Default)]
struct Failures {
    failed: HashMap<(u64, Vec<u32>), (String, String)>,
    pending: Vec<String>,
}

fn failures() -> &'static Mutex<Failures> {
    static FAILURES: OnceLock<Mutex<Failures>> = OnceLock::new();
    FAILURES.get_or_init(Default::default)
}

/// Marks `plugin` failed for the rest of the process and reports it, once per plugin.
fn report(plugin: &WasmPlugin, message: String) {
    let mut failures = failures().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !failures.failed.contains_key(&plugin.key()) {
        let text = format!("the audio plugin {} failed: {message}", plugin.name);
        eprintln!("{text}");
        failures.failed.insert(plugin.key(), (plugin.name.clone(), message));
        failures.pending.push(text);
        FAILURE_COUNT.fetch_add(1, Ordering::Release);
    }
}

/// How many plugins have failed in this process.
static FAILURE_COUNT: AtomicU64 = AtomicU64::new(0);

/// How many plugins have failed in this process so far. A playback that sees it change drops the
/// audio it mixed ahead and its filter caches at once, so audio a plugin gave before it failed is
/// never heard again (user chốt 2026-12-12).
pub fn audio_plugin_failure_count() -> u64 {
    FAILURE_COUNT.load(Ordering::Acquire)
}

/// Why `plugin` failed in this process, if it did: its stage gives silence and an export refuses it.
pub fn audio_plugin_failure(plugin: &WasmPlugin) -> Option<String> {
    failures().lock().unwrap_or_else(std::sync::PoisonError::into_inner).failed.get(&plugin.key()).map(|(_, why)| why.clone())
}

/// Every plugin that failed in this process: its name (`"<pack id>/wasm/<file>"` for a pack's) and
/// why, sorted, for the package manager to mark the pack broken.
pub fn failed_audio_plugins() -> Vec<(String, String)> {
    let mut failed: Vec<(String, String)> = failures().lock().unwrap_or_else(std::sync::PoisonError::into_inner).failed.values().cloned().collect();
    failed.sort();
    failed.dedup_by(|a, b| a.0 == b.0);
    failed
}

/// Starts `plugin` once (unless it failed already) so a failure of `gpufx_init` shows before a run
/// needs it; the instance is kept for the next run of this thread.
pub fn probe_audio_plugin(plugin: &Arc<WasmPlugin>) -> Result<(), String> {
    if let Some(message) = audio_plugin_failure(plugin) {
        return Err(message);
    }
    let runner = WasmRunner::new(&WasmSlot(Some(plugin.clone())), 0);
    match runner.running {
        Some(_) => Ok(()),
        None => Err(audio_plugin_failure(plugin).unwrap_or_else(|| "it did not start".to_owned())),
    }
}

/// The plugin failures since the last call, each plugin reported once per process.
pub fn take_audio_plugin_errors() -> Vec<String> {
    std::mem::take(&mut failures().lock().unwrap_or_else(std::sync::PoisonError::into_inner).pending)
}

/// A `wasm` stage of a processor: an instance of the plugin, reset, for one run.
pub(crate) struct WasmRunner {
    plugin: Option<Arc<WasmPlugin>>,
    running: Option<Running>,
    /// The plugin failed: the stage gives silence.
    silent: bool,
    clip_start: i64,
}

impl std::fmt::Debug for WasmRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmRunner").field("plugin", &self.plugin.as_ref().map(|plugin| &plugin.name)).field("running", &self.running.is_some()).field("silent", &self.silent).finish()
    }
}

impl WasmRunner {
    /// A runner of `slot` for a clip whose audio starts at timeline sample `clip_start`. Without a
    /// plugin the stage passes its input through; with one that failed or cannot start, it gives
    /// silence.
    pub(crate) fn new(slot: &WasmSlot, clip_start: i64) -> Self {
        let Some(plugin) = slot.0.clone() else { return WasmRunner { plugin: None, running: None, silent: false, clip_start } };
        if audio_plugin_failure(&plugin).is_some() {
            return WasmRunner { plugin: Some(plugin), running: None, silent: true, clip_start };
        }
        let pooled = POOL.with(|pool| pool.borrow_mut().get_mut(&plugin.key()).and_then(Vec::pop));
        let running = match pooled.map_or_else(|| start(&plugin.module, &plugin.values), Ok).and_then(|mut running| running.reset().map(|()| running)) {
            Ok(running) => Some(running),
            Err(message) => {
                report(&plugin, message);
                None
            }
        };
        let silent = running.is_none();
        WasmRunner { plugin: Some(plugin), running, silent, clip_start }
    }

    /// Runs `frames`, whose first frame is timeline sample `start`, in place.
    pub(crate) fn run(&mut self, start: i64, frames: &mut [[f64; 2]]) {
        if self.silent {
            frames.fill([0.0; 2]);
            return;
        }
        let Some(running) = self.running.as_mut() else { return };
        for (index, piece) in frames.chunks_mut(WASM_MAX_FRAMES).enumerate() {
            let at = start + (index * WASM_MAX_FRAMES) as i64;
            if let Err(message) = running.process(at - self.clip_start, piece) {
                // The whole call goes silent, the pieces done before too: never half a block.
                frames.fill([0.0; 2]);
                self.running = None;
                self.silent = true;
                if let Some(plugin) = &self.plugin {
                    report(plugin, message);
                }
                return;
            }
        }
    }
}

impl Drop for WasmRunner {
    fn drop(&mut self) {
        if let (Some(plugin), Some(running)) = (&self.plugin, self.running.take()) {
            // A thread being torn down has no pool any more: the instance just goes.
            let _ = POOL.try_with(|pool| {
                let mut pool = pool.borrow_mut();
                let idle = pool.entry(plugin.key()).or_default();
                if idle.len() < POOLED_PER_PLUGIN {
                    idle.push(running);
                }
            });
        }
    }
}
