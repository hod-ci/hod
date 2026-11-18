//! cel-go's type checker, running as a WASI reactor module in wasmtime.
//!
//! The module (built from `celcheck/`) is embedded in the binary. wasmtime
//! compiles it to machine code on first use, about a second and a half, and
//! caches the result in the user's cache directory; later loads take about a
//! millisecond.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use wasmtime::{Engine, Linker, Memory, Module, Store, TypedFunc};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1::{self, WasiP1Ctx};

use crate::Error;

static MODULE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/celcheck.wasm"));

/// A variable declared for an expression: a name such as `event` or
/// `vars.is_release`, and a CEL type such as `kiln.v1.Event`, `bool`,
/// `list(string)` or `map(string, kiln.v1.JobResult)`.
#[derive(Debug, Clone, Serialize)]
pub struct Decl {
    /// Variable name; may be qualified (`vars.version`).
    pub name: String,
    /// CEL type name.
    #[serde(rename = "type")]
    pub ty: String,
}

impl Decl {
    /// A declaration of `name` with type `ty`.
    pub fn new(name: impl Into<String>, ty: impl Into<String>) -> Self {
        Decl {
            name: name.into(),
            ty: ty.into(),
        }
    }
}

/// The result of checking one expression.
#[derive(Debug, Clone)]
pub struct Checked {
    /// The CEL type of the result, such as `bool`. `None` when there are issues.
    pub result_type: Option<String>,
    /// Syntax and type errors.
    pub issues: Vec<Issue>,
    /// cel-go's estimate of the cost of evaluating the expression.
    pub cost: Cost,
}

/// One syntax or type error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Byte offset in the expression source.
    pub offset: usize,
    /// cel-go's message.
    pub message: String,
}

/// An estimated range of evaluation cost, in cel-go's cost units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    /// Lowest estimate.
    pub min: u64,
    /// Highest estimate; compare with [`crate::COST_LIMIT`].
    pub max: u64,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Request<'a> {
    Init { descriptors: String },
    Check { source: &'a str, decls: &'a [Decl] },
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Response {
    #[serde(rename = "type")]
    ty: Option<String>,
    errors: Vec<ResponseIssue>,
    cost_min: u64,
    cost_max: u64,
    fatal: Option<String>,
}

#[derive(Deserialize)]
struct ResponseIssue {
    offset: usize,
    msg: String,
}

/// cel-go's type checker. One instance holds Kiln's descriptors and checks any
/// number of expressions. It isn't thread-safe; create one per thread.
pub struct Checker {
    store: Store<WasiP1Ctx>,
    alloc: TypedFunc<i32, u32>,
    call: TypedFunc<(), u64>,
    memory: Memory,
}

impl Checker {
    /// Loads the checker with a serialized `FileDescriptorSet` holding every
    /// message type that declarations refer to.
    pub fn new(descriptor_set: &[u8]) -> Result<Checker, Error> {
        let engine = Engine::default();
        let module = load_module(&engine)?;
        let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |c| c).map_err(wasm_err)?;
        let mut store = Store::new(&engine, WasiCtxBuilder::new().inherit_stderr().build_p1());
        let instance = linker.instantiate(&mut store, &module).map_err(wasm_err)?;
        if let Ok(init) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            init.call(&mut store, ()).map_err(wasm_err)?;
        }
        let alloc = instance
            .get_typed_func(&mut store, "alloc")
            .map_err(wasm_err)?;
        let call = instance
            .get_typed_func(&mut store, "call")
            .map_err(wasm_err)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| Error::new("CEL checker module has no memory export"))?;
        let mut checker = Checker {
            store,
            alloc,
            call,
            memory,
        };
        let descriptors = base64::engine::general_purpose::STANDARD.encode(descriptor_set);
        checker.request(&Request::Init { descriptors })?;
        Ok(checker)
    }

    /// Type-checks `source` with these variables declared.
    pub fn check(&mut self, source: &str, decls: &[Decl]) -> Result<Checked, Error> {
        let r = self.request(&Request::Check { source, decls })?;
        Ok(Checked {
            result_type: r.ty,
            issues: r
                .errors
                .into_iter()
                .map(|e| Issue {
                    offset: e.offset,
                    message: e.msg,
                })
                .collect(),
            cost: Cost {
                min: r.cost_min,
                max: r.cost_max,
            },
        })
    }

    fn request(&mut self, req: &Request<'_>) -> Result<Response, Error> {
        let bytes = serde_json::to_vec(req).map_err(|e| Error::new(e.to_string()))?;
        let len =
            i32::try_from(bytes.len()).map_err(|_| Error::new("CEL check request too large"))?;
        let ptr = self.alloc.call(&mut self.store, len).map_err(wasm_err)?;
        self.memory
            .write(&mut self.store, ptr as usize, &bytes)
            .map_err(|e| Error::new(e.to_string()))?;
        let packed = self.call.call(&mut self.store, ()).map_err(wasm_err)?;
        let (ptr, len) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
        let out = self
            .memory
            .data(&self.store)
            .get(ptr..ptr + len)
            .ok_or_else(|| Error::new("CEL checker returned an out-of-bounds response"))?;
        let resp: Response = serde_json::from_slice(out)
            .map_err(|e| Error::new(format!("CEL checker response: {e}")))?;
        match resp.fatal {
            Some(f) => Err(Error::new(format!("CEL checker: {f}"))),
            None => Ok(resp),
        }
    }
}

fn wasm_err(e: wasmtime::Error) -> Error {
    Error::new(format!("CEL checker module: {e:#}"))
}

/// Compiles the embedded module, or loads it from the cache.
fn load_module(engine: &Engine) -> Result<Module, Error> {
    let mut h = DefaultHasher::new();
    MODULE.hash(&mut h);
    engine.precompile_compatibility_hash().hash(&mut h);
    let cached = cache_dir().map(|d| d.join(format!("celcheck-{:016x}.cwasm", h.finish())));

    // SAFETY: the file was written by `Module::serialize` below for this module
    // and engine configuration (the name hashes both), and deserialize checks
    // the wasmtime version and settings. It lives in the user's own cache
    // directory.
    if let Some(path) = &cached
        && path.exists()
        && let Ok(m) = unsafe { Module::deserialize_file(engine, path) }
    {
        return Ok(m);
    }

    let module = Module::new(engine, MODULE).map_err(wasm_err)?;

    // Best effort: without a cache, every run compiles the module again.
    if let (Some(path), Ok(bytes)) = (&cached, module.serialize())
        && let Some(dir) = path.parent()
    {
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::create_dir_all(dir).is_ok() && std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    Ok(module)
}

/// Kiln's cache directory: `$KILN_CACHE_DIR`, else `$XDG_CACHE_HOME/kiln`,
/// else `~/.cache/kiln`.
pub fn cache_dir() -> Option<PathBuf> {
    let var = |k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("KILN_CACHE_DIR")
        .or_else(|| var("XDG_CACHE_HOME").map(|d| d.join("kiln")))
        .or_else(|| var("HOME").map(|d| d.join(".cache/kiln")))
        .or_else(|| var("LOCALAPPDATA").map(|d| d.join("kiln")))
}
