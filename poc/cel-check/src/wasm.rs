//! cel-go's checker, running as a WASI reactor module inside wasmtime.

use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use wasmtime::{Engine, Instance, Linker, Memory, Module, Store, TypedFunc};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1::{self, WasiP1Ctx};

pub struct CelGo {
    store: Store<WasiP1Ctx>,
    alloc: TypedFunc<i32, u32>,
    call: TypedFunc<(), u64>,
    memory: Memory,
}

pub struct LoadTimes {
    /// Compiling the module to machine code, or loading the cached `.cwasm`.
    pub compile: Duration,
    pub from_cache: bool,
    /// Instantiating, running Go's runtime init, and building the cel-go env.
    pub init: Duration,
}

impl CelGo {
    pub fn load(wasm: &Path, descriptors: &[u8]) -> wasmtime::Result<(CelGo, LoadTimes)> {
        let engine = Engine::default();
        let cached = wasm.with_extension("cwasm");
        let t = Instant::now();
        let from_cache = cached.exists();
        let module = if from_cache {
            // SAFETY: the .cwasm was written by Module::serialize below, by this
            // same wasmtime version (deserialize checks that).
            unsafe { Module::deserialize_file(&engine, &cached)? }
        } else {
            let m = Module::from_file(&engine, wasm)?;
            std::fs::write(&cached, m.serialize()?)?;
            m
        };
        let compile = t.elapsed();

        let t = Instant::now();
        let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |c| c)?;
        let mut store = Store::new(&engine, WasiCtxBuilder::new().inherit_stderr().build_p1());
        let instance: Instance = linker.instantiate(&mut store, &module)?;
        if let Ok(init) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            init.call(&mut store, ())?;
        }
        let alloc = instance.get_typed_func(&mut store, "alloc")?;
        let call = instance.get_typed_func(&mut store, "call")?;
        let memory = instance.get_memory(&mut store, "memory").expect("memory export");
        let mut go = CelGo { store, alloc, call, memory };
        let b64 = base64::engine::general_purpose::STANDARD.encode(descriptors);
        let r = go.request(&json!({"op": "init", "descriptors": b64}))?;
        if let Some(f) = r.get("fatal") {
            wasmtime::bail!("init: {f}");
        }
        Ok((go, LoadTimes { compile, from_cache, init: t.elapsed() }))
    }

    pub fn request(&mut self, req: &Value) -> wasmtime::Result<Value> {
        let bytes = serde_json::to_vec(req)?;
        let ptr = self.alloc.call(&mut self.store, bytes.len() as i32)?;
        self.memory.write(&mut self.store, ptr as usize, &bytes)?;
        let r = self.call.call(&mut self.store, ())?;
        let (ptr, len) = ((r >> 32) as usize, (r & 0xffff_ffff) as usize);
        let out = &self.memory.data(&self.store)[ptr..ptr + len];
        Ok(serde_json::from_slice(out)?)
    }

    /// Checks `source` with these variables declared; returns the result
    /// type, or errors as (byte offset in source, message), and cel-go's cost estimate.
    pub fn check(&mut self, source: &str, decls: &[(String, String)]) -> wasmtime::Result<Checked> {
        let decls: Vec<Value> = decls.iter().map(|(n, t)| json!({"name": n, "type": t})).collect();
        let r = self.request(&json!({"op": "check", "source": source, "decls": decls}))?;
        if let Some(f) = r.get("fatal") {
            wasmtime::bail!("check: {f}");
        }
        let errors = r["errors"]
            .as_array()
            .map(|es| es.iter().map(|e| (e["offset"].as_u64().unwrap() as usize, e["msg"].as_str().unwrap().to_string())).collect())
            .unwrap_or_default();
        Ok(Checked {
            ty: r["type"].as_str().map(str::to_string),
            errors,
            cost: (r["cost_min"].as_u64().unwrap_or(0), r["cost_max"].as_u64().unwrap_or(0)),
        })
    }
}

pub struct Checked {
    pub ty: Option<String>,
    pub errors: Vec<(usize, String)>,
    pub cost: (u64, u64),
}
