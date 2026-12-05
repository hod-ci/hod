//! cel-go's type checker, running as a WASI reactor module in wasmtime.
//!
//! The module (built from `celcheck/`) is embedded in the binary. wasmtime
//! compiles it to machine code on first use, a few seconds, and caches the
//! result in the user's cache directory; later loads take about a
//! millisecond.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use wasmtime::{Engine, Linker, Memory, Module, Store, TypedFunc};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1::{self, WasiP1Ctx};

use crate::Error;

static MODULE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/celcheck.wasm"));

/// A variable declared for an expression: a name such as `event` or
/// `vars.is_release`, and a CEL type such as `hod.v1.Event`, `bool`,
/// `list(string)` or `map(string, hod.v1.JobResult)`.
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

/// cel-go's type checker. One instance holds Hod's descriptors and checks any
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
    load_module_in(engine, module_cache_dir().as_deref())
}

/// Loads the compiled module from `dir`, or compiles it and saves it there.
///
/// Compiling takes about 20 CPU-seconds, so processes that start at once (a
/// parallel test run) must not all do it: the first takes a lock on the
/// module's lock file, and the others wait for it and then load what it
/// saved. Without a usable `dir`, every call compiles.
fn load_module_in(engine: &Engine, dir: Option<&Path>) -> Result<Module, Error> {
    let mut h = DefaultHasher::new();
    MODULE.hash(&mut h);
    engine.precompile_compatibility_hash().hash(&mut h);
    let name = format!("celcheck-{:016x}", h.finish());
    let Some(dir) = dir else {
        return Module::new(engine, MODULE).map_err(wasm_err);
    };
    let path = dir.join(format!("{name}.cwasm"));
    if let Some(m) = load_cached(engine, &path) {
        return Ok(m);
    }

    // Best effort from here: a cache that can't be written only costs time.
    let lock = std::fs::create_dir_all(dir)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(format!("{name}.lock")))
        })
        .and_then(|f| f.lock().map(|()| f));
    // Another process may have saved it while this one waited.
    if lock.is_ok()
        && let Some(m) = load_cached(engine, &path)
    {
        return Ok(m);
    }
    let module = Module::new(engine, MODULE).map_err(wasm_err)?;
    if let Ok(bytes) = module.serialize() {
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        if write_private(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            prune(dir, &name, SystemTime::now() - PRUNE_AFTER);
        }
    }
    drop(lock);
    Ok(module)
}

/// Compiled modules not used for this long are deleted when a new one is
/// saved. Each build of Hod has its own (an installed `hod` and a
/// development build at once), so old ones go by age, not all at once.
const PRUNE_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);

/// Writes `bytes` to a new file at `path` that only this user can read
/// (on unix), and flushes it to disk.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    // A leftover of a process that had this one's id.
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// The module saved at `path`, marked as used, if there is a usable one.
#[allow(
    unsafe_code,
    reason = "wasmtime has no safe way to load a precompiled module"
)]
fn load_cached(engine: &Engine, path: &Path) -> Option<Module> {
    let file = open_cached(path)?;
    let _ = file.set_modified(SystemTime::now());
    // SAFETY: loading runs the file as machine code, so it must be what
    // `Module::serialize` wrote in `load_module_in`. `open_cached` opened it
    // without following links and checked it, through the same open file,
    // is a regular file of this user's that no group or other can write, so only
    // this user (or root) can have written it. Its name hashes the module
    // and the engine configuration, and deserialize checks the wasmtime
    // version and settings.
    unsafe { Module::deserialize_open_file(engine, file) }.ok()
}

/// `path`, opened, if it is a saved module this process may load: not a
/// link, a regular file, owned by this user and writable by no one else,
/// group included. Modules saved before they were written 0600 are often
/// 0664 (umask 002): they are refused once, and the module compiled then
/// replaces them with a 0600 file.
#[cfg(unix)]
fn open_cached(path: &Path) -> Option<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::fs::MetadataExt as _;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = std::fs::File::from(rustix::fs::open(path, flags, Mode::empty()).ok()?);
    let meta = file.metadata().ok()?;
    let ours = meta.is_file()
        && meta.uid() == rustix::process::geteuid().as_raw()
        && meta.mode() & 0o022 == 0;
    ours.then_some(file)
}

/// `path`, opened, if it is a saved module: with write access if it can
/// be had, as marking it used needs it here, else read-only (then it just
/// isn't marked).
#[cfg(not(unix))]
fn open_cached(path: &Path) -> Option<std::fs::File> {
    std::fs::File::options()
        .read(true)
        .write(true)
        .open(path)
        .or_else(|_| std::fs::File::open(path))
        .ok()
        .filter(|f| f.metadata().is_ok_and(|m| m.is_file()))
}

/// Deletes the compiled modules in `dir` last used before `before`, with
/// their lock files and leftover temporary files, except those of the module
/// named `keep`.
fn prune(dir: &Path, keep: &str, before: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = name.split('.').next() == Some(keep);
        if ours || !name.starts_with("celcheck-") {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t < before);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Where the compiled checker module is kept: `$HOD_CELCHECK_CACHE`, else
/// [`cache_dir`]. Tests that give each run its own `HOD_CACHE_DIR` set it
/// to one shared directory, so they don't each compile the module.
fn module_cache_dir() -> Option<PathBuf> {
    env_path("HOD_CELCHECK_CACHE").or_else(cache_dir)
}

/// Hod's cache directory: `$HOD_CACHE_DIR`, else `$XDG_CACHE_HOME/hod`,
/// else `~/.cache/hod`, else `%LOCALAPPDATA%\hod`.
pub fn cache_dir() -> Option<PathBuf> {
    env_path("HOD_CACHE_DIR")
        .or_else(|| env_path("XDG_CACHE_HOME").map(|d| d.join("hod")))
        .or_else(|| env_path("HOME").map(|d| d.join(".cache/hod")))
        .or_else(|| env_path("LOCALAPPDATA").map(|d| d.join("hod")))
}

/// The path in the environment variable `name`, unless it is unset or
/// empty.
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hod-cel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Loads that start at once compile the module once: one saved module,
    /// and every load works.
    #[test]
    fn concurrent_loads_share_one_compiled_module() {
        let dir = temp_dir("concurrent");
        let loads: Vec<_> = (0..4)
            .map(|_| {
                let dir = dir.clone();
                std::thread::spawn(move || load_module_in(&Engine::default(), Some(&dir)).is_ok())
            })
            .collect();
        for l in loads {
            assert!(l.join().unwrap());
        }
        let saved: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".cwasm") || n.contains(".tmp"))
            .collect();
        assert_eq!(saved.len(), 1, "{saved:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A saved module is this user's alone, and one that others could have
    /// written, or a link, isn't loaded.
    #[cfg(unix)]
    #[test]
    fn a_cached_module_is_loaded_only_if_it_is_ours() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("trust");
        let engine = Engine::default();
        load_module_in(&engine, Some(&dir)).unwrap();
        let path = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|x| x == "cwasm"))
            .unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let chmod = |p: &Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        assert_eq!(mode(&path), 0o600);
        assert!(load_cached(&engine, &path).is_some());

        chmod(&path, 0o666);
        assert!(load_cached(&engine, &path).is_none(), "world-writable");
        chmod(&path, 0o664);
        assert!(load_cached(&engine, &path).is_none(), "group-writable");
        // The next load compiles it again and saves it 0600.
        load_module_in(&engine, Some(&dir)).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(load_cached(&engine, &path).is_some());

        let link = dir.join("link.cwasm");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(load_cached(&engine, &link).is_none(), "a link");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn modules_unused_for_a_week_are_pruned() {
        let dir = temp_dir("prune");
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let file = |name: &str, age_days: u64| {
            let path = dir.join(name);
            let f = std::fs::File::create(&path).unwrap();
            f.set_modified(now - Duration::from_secs(age_days * 24 * 3600))
                .unwrap();
        };
        file("celcheck-old.cwasm", 8);
        file("celcheck-old.lock", 8);
        file("celcheck-recent.cwasm", 2);
        file("celcheck-mine.cwasm", 30);
        file("celcheck-mine.lock", 30);
        file("runs-not-ours", 30);
        prune(&dir, "celcheck-mine", now - PRUNE_AFTER);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "celcheck-mine.cwasm",
                "celcheck-mine.lock",
                "celcheck-recent.cwasm",
                "runs-not-ours"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
