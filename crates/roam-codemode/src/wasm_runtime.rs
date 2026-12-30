//! `wasmtime` + `wasmtime-wasi` host for pinned `quickjs-wasi` (`3.6.2`) `quickjs.wasm`.

use crate::discovery::NamespaceCatalog;
use crate::host_bridge::IsolateState;
use crate::names::to_codemode_identifier;
use crate::prelude::PRELUDE_JS;
use crate::source::{CodemodeSourceOptions, parse_codemode_source};
use crate::types::{
    CodemodeError, CodemodeErrorKind, CodemodeExecutionRequest, CodemodeExecutionResult, CodemodeHostBridge,
    CodemodeLimits, CodemodeStoreWrites, CodemodeToolSpec,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::watch;
use wasmtime::{
    AsContextMut, Caller, Config, Engine, Extern, Instance, Linker, Memory, Module, Store, StoreLimitsBuilder, Trap,
    TypedFunc,
};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1;

pub const QUICKJS_WASM_VERSION: &str = "3.6.2";
pub const QUICKJS_WASM_SHA256: &str = "d4c9375f2b1ca4dc95f72c8aa2982a7a9951ac8011490d79c6582df732b4bbd9";
const QUICKJS_WASM_BYTES: &[u8] = include_bytes!("../vendor/quickjs-wasi/quickjs.wasm");

struct QjsIo {
    memory: Memory,
    malloc: TypedFunc<i32, i32>,
    free: TypedFunc<i32, ()>,
    qjs_new_string: TypedFunc<(i32, i32), i32>,
    qjs_get_string_len: TypedFunc<(i32, i32), i32>,
    qjs_free_cstring: TypedFunc<i32, ()>,
}

impl QjsIo {
    fn alloc_cstr(
        &self,
        mut ctx: impl AsContextMut<Data = IsolateState>,
        text: &str,
    ) -> Result<(i32, i32), wasmtime::Error> {
        let bytes = text.as_bytes();
        let len = i32::try_from(bytes.len()).map_err(|e| wasmtime::Error::msg(e.to_string()))?;
        let ptr = self.malloc.call(&mut ctx, len + 1)?;
        if ptr == 0 {
            return Err(wasmtime::Error::msg("wasm malloc failed (out of memory)"));
        }
        let base = usize::try_from(ptr).map_err(|e| wasmtime::Error::msg(e.to_string()))?;
        self.memory.write(&mut ctx, base, bytes)?;
        self.memory.write(&mut ctx, base + bytes.len(), &[0u8])?;
        Ok((ptr, len))
    }

    fn new_js_string(
        &self,
        mut ctx: impl AsContextMut<Data = IsolateState>,
        text: &str,
    ) -> Result<i32, wasmtime::Error> {
        let (ptr, len) = self.alloc_cstr(&mut ctx, text)?;
        let val = self.qjs_new_string.call(&mut ctx, (ptr, len));
        let _ = self.free.call(&mut ctx, ptr);
        val
    }

    fn read_js_string(
        &self,
        mut ctx: impl AsContextMut<Data = IsolateState>,
        val_ptr: i32,
    ) -> Result<String, wasmtime::Error> {
        let len_slot = self.malloc.call(&mut ctx, 4)?;
        if len_slot == 0 {
            return Err(wasmtime::Error::msg("wasm malloc failed"));
        }
        let cstr_ptr = self.qjs_get_string_len.call(&mut ctx, (val_ptr, len_slot))?;
        let mut len_bytes = [0u8; 4];
        self.memory
            .read(&ctx, usize::try_from(len_slot).unwrap_or(0), &mut len_bytes)?;
        let _ = self.free.call(&mut ctx, len_slot);
        if cstr_ptr == 0 {
            return Ok(String::new());
        }
        let mut buf = vec![0u8; usize::try_from(u32::from_le_bytes(len_bytes)).unwrap_or(0)];
        self.memory
            .read(&ctx, usize::try_from(cstr_ptr).unwrap_or(0), &mut buf)?;
        let _ = self.qjs_free_cstring.call(&mut ctx, cstr_ptr);
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

struct QjsExports {
    io: QjsIo,
    initialize: TypedFunc<(), ()>,
    qjs_init: TypedFunc<(), i32>,
    qjs_destroy: TypedFunc<(), ()>,
    qjs_set_memory_limit: TypedFunc<i32, ()>,
    qjs_set_max_stack_size: TypedFunc<i32, ()>,
    qjs_set_interrupt_handler: TypedFunc<i32, ()>,
    qjs_eval: TypedFunc<(i32, i32, i32, i32), i32>,
    qjs_new_host_function: TypedFunc<(i32, i32, i32), i32>,
    qjs_get_global: TypedFunc<(), i32>,
    qjs_set_prop_string: TypedFunc<(i32, i32, i32), i32>,
    qjs_is_exception: TypedFunc<i32, i32>,
    qjs_get_exception: TypedFunc<(), i32>,
    qjs_free_value: TypedFunc<i32, ()>,
    qjs_is_job_pending: TypedFunc<(), i32>,
    qjs_execute_pending_job: TypedFunc<(), i32>,
}

impl QjsExports {
    fn from_instance(store: &mut Store<IsolateState>, instance: &Instance) -> Result<Self, String> {
        let memory = instance
            .get_memory(&mut *store, "memory")
            .ok_or_else(|| "quickjs.wasm missing `memory` export".to_owned())?;
        let io = QjsIo {
            memory,
            malloc: typed_export(store, instance, "malloc")?,
            free: typed_export(store, instance, "free")?,
            qjs_new_string: typed_export(store, instance, "qjs_new_string")?,
            qjs_get_string_len: typed_export(store, instance, "qjs_get_string_len")?,
            qjs_free_cstring: typed_export(store, instance, "qjs_free_cstring")?,
        };
        Ok(Self {
            io,
            initialize: typed_export(store, instance, "_initialize")?,
            qjs_init: typed_export(store, instance, "qjs_init")?,
            qjs_destroy: typed_export(store, instance, "qjs_destroy")?,
            qjs_set_memory_limit: typed_export(store, instance, "qjs_set_memory_limit")?,
            qjs_set_max_stack_size: typed_export(store, instance, "qjs_set_max_stack_size")?,
            qjs_set_interrupt_handler: typed_export(store, instance, "qjs_set_interrupt_handler")?,
            qjs_eval: typed_export(store, instance, "qjs_eval")?,
            qjs_new_host_function: typed_export(store, instance, "qjs_new_host_function")?,
            qjs_get_global: typed_export(store, instance, "qjs_get_global")?,
            qjs_set_prop_string: typed_export(store, instance, "qjs_set_prop_string")?,
            qjs_is_exception: typed_export(store, instance, "qjs_is_exception")?,
            qjs_get_exception: typed_export(store, instance, "qjs_get_exception")?,
            qjs_free_value: typed_export(store, instance, "qjs_free_value")?,
            qjs_is_job_pending: typed_export(store, instance, "qjs_is_job_pending")?,
            qjs_execute_pending_job: typed_export(store, instance, "qjs_execute_pending_job")?,
        })
    }

    fn eval_checked(&self, store: &mut Store<IsolateState>, code: &str, filename: &str) -> Result<(), wasmtime::Error> {
        let (code_ptr, code_len) = self.io.alloc_cstr(&mut *store, code)?;
        let (fn_ptr, _) = self.io.alloc_cstr(&mut *store, filename)?;
        let res = self.qjs_eval.call(&mut *store, (code_ptr, code_len, fn_ptr, 0));
        let _ = self.io.free.call(&mut *store, code_ptr);
        let _ = self.io.free.call(&mut *store, fn_ptr);
        let val = res?;
        let is_exc = self.qjs_is_exception.call(&mut *store, val)? != 0;
        let _ = self.qjs_free_value.call(&mut *store, val);
        if is_exc {
            return Err(wasmtime::Error::msg(format!(
                "JS_EXCEPTION:{}",
                self.take_exception(store)
            )));
        }
        Ok(())
    }

    fn take_exception(&self, store: &mut Store<IsolateState>) -> String {
        let Ok(exc) = self.qjs_get_exception.call(&mut *store, ()) else {
            return "script exception".to_owned();
        };
        let msg = self
            .io
            .read_js_string(&mut *store, exc)
            .unwrap_or_else(|_| "script exception".to_owned());
        let _ = self.qjs_free_value.call(&mut *store, exc);
        msg
    }

    fn init_runtime(&self, store: &mut Store<IsolateState>, limits: &CodemodeLimits) -> Result<(), wasmtime::Error> {
        self.initialize.call(&mut *store, ())?;
        if self.qjs_init.call(&mut *store, ())? != 0 {
            return Err(wasmtime::Error::msg("qjs_init returned non-zero"));
        }
        self.qjs_set_memory_limit
            .call(&mut *store, i32::try_from(limits.max_heap_bytes).unwrap_or(i32::MAX))?;
        self.qjs_set_max_stack_size.call(
            &mut *store,
            i32::try_from(limits.max_stack_bytes).unwrap_or(1024 * 1024),
        )?;
        self.qjs_set_interrupt_handler.call(&mut *store, 1)?;
        let (ptr, len) = self.io.alloc_cstr(&mut *store, "__roam_host_call")?;
        let host_fn = self.qjs_new_host_function.call(&mut *store, (ptr, len, 1))?;
        let global = self.qjs_get_global.call(&mut *store, ())?;
        let rc = self.qjs_set_prop_string.call(&mut *store, (global, ptr, host_fn))?;
        let _ = self.qjs_free_value.call(&mut *store, global);
        let _ = self.qjs_free_value.call(&mut *store, host_fn);
        let _ = self.io.free.call(&mut *store, ptr);
        if rc < 0 {
            return Err(wasmtime::Error::msg("failed to bind __roam_host_call"));
        }
        Ok(())
    }

    fn run_user_code(
        &self,
        store: &mut Store<IsolateState>,
        tools: &[CodemodeToolSpec],
        store_snapshot: &BTreeMap<String, Value>,
        code: &str,
    ) -> Result<(), wasmtime::Error> {
        let bootstrap = build_prelude_bootstrap(tools, store_snapshot, &store.data().catalog.namespace_names());
        self.eval_checked(store, &bootstrap, "<prelude>")?;
        let wrapped = format!(
            "(async function __roamUserMain() {{\n\"use strict\";\n{code}\n}})().then(function(v){{__roamReportDone(true,v);}},function(e){{if(e===__roamExitSentinel)__roamReportDone(true,undefined);else __roamReportDone(false,e);}});"
        );
        self.eval_checked(store, &wrapped, "<codemode>")?;
        while self.qjs_is_job_pending.call(&mut *store, ())? != 0 {
            if self.qjs_execute_pending_job.call(&mut *store, ())? < 0 {
                return Err(wasmtime::Error::msg(format!(
                    "JS_EXCEPTION:{}",
                    self.take_exception(store)
                )));
            }
        }
        Ok(())
    }
}

fn build_prelude_bootstrap(
    tools: &[CodemodeToolSpec],
    store_snapshot: &BTreeMap<String, Value>,
    namespaces: &[String],
) -> String {
    let entries: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "identifier": to_codemode_identifier(&t.name),
                "namespace": t.namespace,
                "description": t.description,
            })
        })
        .collect();
    let tools_lit = serde_json::to_string(&serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_owned()))
        .unwrap_or_else(|_| "\"[]\"".to_owned());
    let store_lit = serde_json::to_string(&serde_json::to_string(store_snapshot).unwrap_or_else(|_| "{}".to_owned()))
        .unwrap_or_else(|_| "\"{}\"".to_owned());
    let ns_lit = serde_json::to_string(&serde_json::to_string(namespaces).unwrap_or_else(|_| "[]".to_owned()))
        .unwrap_or_else(|_| "\"[]\"".to_owned());
    format!("({PRELUDE_JS})(__roam_host_call, {tools_lit}, {store_lit}, {ns_lit});")
}

fn typed_export<P: wasmtime::WasmParams, R: wasmtime::WasmResults>(
    store: &mut Store<IsolateState>,
    instance: &Instance,
    name: &str,
) -> Result<TypedFunc<P, R>, String> {
    instance
        .get_typed_func::<P, R>(store, name)
        .map_err(|err| format!("quickjs.wasm missing export `{name}`: {err}"))
}

fn caller_typed<P: wasmtime::WasmParams, R: wasmtime::WasmResults>(
    caller: &mut Caller<'_, IsolateState>,
    name: &str,
) -> Option<TypedFunc<P, R>> {
    match caller.get_export(name)? {
        Extern::Func(f) => f.typed::<P, R>(&*caller).ok(),
        _ => None,
    }
}

fn extract_caller_io(caller: &mut Caller<'_, IsolateState>) -> Option<QjsIo> {
    let memory = match caller.get_export("memory")? {
        Extern::Memory(m) => m,
        _ => return None,
    };
    Some(QjsIo {
        memory,
        malloc: caller_typed(caller, "malloc")?,
        free: caller_typed(caller, "free")?,
        qjs_new_string: caller_typed(caller, "qjs_new_string")?,
        qjs_get_string_len: caller_typed(caller, "qjs_get_string_len")?,
        qjs_free_cstring: caller_typed(caller, "qjs_free_cstring")?,
    })
}

fn handle_wasm_host_call(mut caller: Caller<'_, IsolateState>, argc: i32, argv: i32) -> i32 {
    let Some(io) = extract_caller_io(&mut caller) else {
        return 0;
    };
    let mut raw = String::new();
    if argc > 0 && argv != 0 {
        let mut ptr_bytes = [0u8; 4];
        if let Ok(offset) = usize::try_from(argv)
            && io.memory.read(&caller, offset, &mut ptr_bytes).is_ok()
        {
            raw = io
                .read_js_string(&mut caller, i32::from_le_bytes(ptr_bytes))
                .unwrap_or_default();
        }
    }
    let reply = caller.data_mut().handle_host_json(&raw);
    io.new_js_string(&mut caller, &reply).unwrap_or(0)
}

fn register_linker_imports(linker: &mut Linker<IsolateState>) -> Result<(), String> {
    p1::add_to_linker_sync(linker, |s: &mut IsolateState| &mut s.wasi)
        .map_err(|e| format!("failed to wire WASI p1 imports: {e}"))?;
    linker
        .func_wrap("env", "host_get_timezone_offset", |_hi: i32, _lo: i32| -> i32 { 0 })
        .map_err(|e| format!("linker env.host_get_timezone_offset: {e}"))?;
    linker
        .func_wrap("env", "host_interrupt", |caller: Caller<'_, IsolateState>| -> i32 {
            i32::from(caller.data().is_stopped())
        })
        .map_err(|e| format!("linker env.host_interrupt: {e}"))?;
    linker
        .func_wrap("env", "host_promise_rejection", |_p: i32, _r: i32, _h: i32| {})
        .map_err(|e| format!("linker env.host_promise_rejection: {e}"))?;
    linker
        .func_wrap("env", "host_module_normalize", |_b: i32, _n: i32| -> i32 { 0 })
        .map_err(|e| format!("linker env.host_module_normalize: {e}"))?;
    linker
        .func_wrap("env", "host_module_load", |_n: i32, _l: i32| -> i32 { 0 })
        .map_err(|e| format!("linker env.host_module_load: {e}"))?;
    linker
        .func_wrap(
            "env",
            "host_call",
            |caller: Caller<'_, IsolateState>, _np: i32, _nl: i32, _t: i32, argc: i32, argv: i32| -> i32 {
                handle_wasm_host_call(caller, argc, argv)
            },
        )
        .map_err(|e| format!("linker env.host_call: {e}"))?;
    Ok(())
}

struct IsolateRunSpec {
    engine: Engine,
    module: Module,
    session_id: String,
    turn_id: String,
    code: String,
    store_snapshot: BTreeMap<String, Value>,
    options: CodemodeSourceOptions,
    limits: CodemodeLimits,
    bridge: Arc<dyn CodemodeHostBridge>,
    rt_handle: Handle,
    cancel: watch::Receiver<bool>,
    cancel_flag: Arc<AtomicBool>,
    timed_out_flag: Arc<AtomicBool>,
    started: Instant,
}

impl IsolateRunSpec {
    fn build_store(&self, tools: &[CodemodeToolSpec]) -> Result<Store<IsolateState>, CodemodeError> {
        let catalog = NamespaceCatalog::from_tools(tools, &self.bridge.namespace_descriptions());
        let state = IsolateState {
            wasi: WasiCtxBuilder::new().build_p1(),
            store_limits: StoreLimitsBuilder::new()
                .memory_size(self.limits.max_memory_bytes)
                .build(),
            bridge: Arc::clone(&self.bridge),
            rt_handle: self.rt_handle.clone(),
            cancel: self.cancel.clone(),
            cancel_flag: Arc::clone(&self.cancel_flag),
            timed_out_flag: Arc::clone(&self.timed_out_flag),
            catalog,
            session_id: self.session_id.clone(),
            turn_id: self.turn_id.clone(),
            limits: self.limits.clone(),
            output: Vec::new(),
            output_bytes: 0,
            calls: Vec::new(),
            dispatched_call_ids: HashSet::new(),
            next_call_seq: 0,
            done: None,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.store_limits);
        store.epoch_deadline_trap();
        store.set_epoch_deadline(1);
        store
            .set_fuel(self.limits.max_fuel)
            .map_err(|err| sandbox_err(format!("set_fuel: {err}")))?;
        Ok(store)
    }

    fn run_in_store(&self, store: &mut Store<IsolateState>, tools: &[CodemodeToolSpec]) -> Result<(), wasmtime::Error> {
        let mut linker = Linker::new(&self.engine);
        register_linker_imports(&mut linker).map_err(wasmtime::Error::msg)?;
        let instance = linker.instantiate(&mut *store, &self.module)?;
        let exports = QjsExports::from_instance(store, &instance).map_err(wasmtime::Error::msg)?;
        let res = exports
            .init_runtime(store, &self.limits)
            .and_then(|()| exports.run_user_code(store, tools, &self.store_snapshot, &self.code));
        let _ = exports.qjs_destroy.call(&mut *store, ());
        res
    }

    fn execute_blocking(self) -> CodemodeExecutionResult {
        let tools = self.bridge.tools();
        let mut store = match self.build_store(&tools) {
            Ok(s) => s,
            Err(err) => return failed_result(err, self.options, self.started),
        };
        let run_res = self.run_in_store(&mut store, &tools);
        let fuel_consumed = self.limits.max_fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match run_res {
            Ok(()) => store
                .into_data()
                .into_execution_result(self.options, fuel_consumed, elapsed_ms),
            Err(err) => {
                let cerr = map_wasm_error(store.data(), &self.limits, err);
                store.data().error_result(cerr, self.options, fuel_consumed, elapsed_ms)
            }
        }
    }
}

/// Reusable compiled `wasmtime::Engine` + `quickjs-wasi` (`3.6.2`) `Module`.
/// Each execution creates a fresh `Store` and `Instance` with zero cross-session state.
pub struct QuickJsWasmEngine {
    engine: Engine,
    module: Module,
}

impl QuickJsWasmEngine {
    pub fn new() -> Result<Self, CodemodeError> {
        let digest = hex_sha256(QUICKJS_WASM_BYTES);
        if digest != QUICKJS_WASM_SHA256 {
            return Err(sandbox_err(format!(
                "quickjs.wasm SHA-256 mismatch: expected {QUICKJS_WASM_SHA256}, got {digest}"
            )));
        }
        let mut config = Config::new();
        config.consume_fuel(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|e| sandbox_err(format!("wasmtime engine init: {e}")))?;
        let module =
            Module::new(&engine, QUICKJS_WASM_BYTES).map_err(|e| sandbox_err(format!("quickjs.wasm compile: {e}")))?;
        Ok(Self { engine, module })
    }

    pub async fn execute(
        &self,
        req: CodemodeExecutionRequest,
        bridge: Arc<dyn CodemodeHostBridge>,
        cancel: watch::Receiver<bool>,
    ) -> CodemodeExecutionResult {
        let started = Instant::now();
        let parsed = match parse_codemode_source(&req.source) {
            Ok(p) => p,
            Err(err) => {
                let cerr = CodemodeError {
                    kind: CodemodeErrorKind::Script,
                    name: Some("CodemodeSourceError".to_owned()),
                    message: err.message,
                    stack: None,
                };
                return failed_result(cerr, CodemodeSourceOptions::default(), started);
            }
        };

        let mut limits = req.limits;
        if let Some(opt_timeout) = parsed.options.timeout_ms {
            limits.wall_clock_ms = limits.wall_clock_ms.min(opt_timeout);
        }

        let cancel_flag = Arc::new(AtomicBool::new(*cancel.borrow()));
        let timed_out_flag = Arc::new(AtomicBool::new(false));
        let watcher = spawn_interrupt_watcher(
            self.engine.clone(),
            cancel.clone(),
            Arc::clone(&cancel_flag),
            Arc::clone(&timed_out_flag),
            limits.wall_clock_ms.max(1),
        );

        let options_for_err = parsed.options.clone();
        let spec = IsolateRunSpec {
            engine: self.engine.clone(),
            module: self.module.clone(),
            session_id: req.session_id,
            turn_id: req.turn_id,
            code: parsed.code,
            store_snapshot: req.store_snapshot,
            options: parsed.options,
            limits,
            bridge,
            rt_handle: Handle::current(),
            cancel,
            cancel_flag,
            timed_out_flag,
            started,
        };

        let join = tokio::task::spawn_blocking(move || spec.execute_blocking()).await;
        watcher.abort();
        join.unwrap_or_else(|e| {
            failed_result(
                sandbox_err(format!("codemode worker panic: {e}")),
                options_for_err,
                started,
            )
        })
    }
}

fn spawn_interrupt_watcher(
    engine: Engine,
    mut cancel: watch::Receiver<bool>,
    cancel_flag: Arc<AtomicBool>,
    timed_out_flag: Arc<AtomicBool>,
    wall_ms: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(wall_ms)) => {
                timed_out_flag.store(true, Ordering::Release);
                cancel_flag.store(true, Ordering::Release);
                engine.increment_epoch();
            }
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    cancel_flag.store(true, Ordering::Release);
                    engine.increment_epoch();
                }
            }
        }
    })
}

fn map_wasm_error(data: &IsolateState, limits: &CodemodeLimits, err: wasmtime::Error) -> CodemodeError {
    let msg = err.to_string();
    if let Some(&trap) = err.downcast_ref::<Trap>() {
        return match trap {
            Trap::OutOfFuel => CodemodeError {
                kind: CodemodeErrorKind::FuelExhausted,
                name: Some("FuelExhausted".to_owned()),
                message: format!("codemode fuel limit ({}) exhausted", limits.max_fuel),
                stack: None,
            },
            Trap::Interrupt => data.classify_error_message("interrupted", "AbortError"),
            _ => CodemodeError {
                kind: CodemodeErrorKind::Sandbox,
                name: Some("WasmTrap".to_owned()),
                message: msg,
                stack: None,
            },
        };
    }
    if let Some(js_msg) = msg.strip_prefix("JS_EXCEPTION:") {
        return data.classify_error_message(js_msg, "Error");
    }
    let classified = data.classify_error_message(&msg, "SandboxError");
    if classified.kind == CodemodeErrorKind::Script {
        sandbox_err(msg)
    } else {
        classified
    }
}

fn sandbox_err(message: String) -> CodemodeError {
    CodemodeError {
        kind: CodemodeErrorKind::Sandbox,
        name: Some("SandboxError".to_owned()),
        message,
        stack: None,
    }
}

fn failed_result(
    error: CodemodeError,
    parsed_options: CodemodeSourceOptions,
    started: Instant,
) -> CodemodeExecutionResult {
    CodemodeExecutionResult {
        ok: false,
        value: None,
        error: Some(error),
        output: Vec::new(),
        calls: Vec::new(),
        store_writes: CodemodeStoreWrites::default(),
        parsed_options,
        fuel_consumed: 0,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}
